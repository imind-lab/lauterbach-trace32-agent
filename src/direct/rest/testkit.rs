//! `rest` 单元测试的共享夹具（Backend Modularization Task 4）。
//!
//! 原来这一整套夹具住在 `rest/mod.rs` 的 `#[cfg(test)] mod tests` 里。Task 4 把
//! `mod.rs` 拆成 `router` / `providers` / `sessions` 三份后，同几行夹具（临时 HOME、
//! `Config` 构造、config.json 读写、`Core` 装配）要被多个测试模块引用 —— 复制三份
//! 会让「临时目录怎么命名」这种细节分叉，所以抽出来一处。
//!
//! **这不是新抽象**：函数体逐字搬过来，只是从 `mod tests` 的私有 fn 变成
//! `pub(crate) fn`。断言仍然住在各自的测试模块里。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

use crate::config::Config;
use crate::direct::rest::state::Core;
use crate::safety::SafetyProfile;
use crate::safety::regions::ProtectedRegions;

static NEXT_HOME: AtomicU64 = AtomicU64::new(0);

/// 一次性临时 HOME（`.trace32-agent/` 已建好），进程 id + 计数器 + 纳秒三重
/// 去重，避免并行测试互相踩同一个目录。
pub(crate) fn tmp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "t32-rest-{}-{}-{}-{}",
        tag,
        std::process::id(),
        NEXT_HOME.fetch_add(1, Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join(".trace32-agent")).unwrap();
    dir
}

/// 只有所述模型/provider 相关字段变化的最小 `Config`。
pub(crate) fn cfg_with_home(home: PathBuf, model: Option<&str>, provider: &str) -> Config {
    Config {
        profile: SafetyProfile::Readonly,
        regions: ProtectedRegions::defaults(),
        host: "localhost".into(),
        port: 20000,
        protocol: "TCP".into(),
        t32sys: PathBuf::from("/tmp/t32"),
        hints: None,
        log_dir: None,
        model: model.map(str::to_string),
        model_provider: provider.into(),
        openai_base_url: "http://localhost:8000/v1".into(),
        openai_api_key: "local".into(),
        provider_display_name: None,
        model_display_name: None,
        servers: PathBuf::from("/tmp/mcpServers.json"),
        cwd: PathBuf::from("/tmp"),
        home,
    }
}

/// Minimal config with only the model/provider-related fields varying.
pub(crate) fn cfg(model: Option<&str>, provider: &str) -> Config {
    cfg_with_home(tmp_home("cfg"), model, provider)
}

pub(crate) fn write_cfg(home: &Path, value: &Value) {
    std::fs::write(
        home.join(".trace32-agent/config.json"),
        serde_json::to_string_pretty(value).unwrap(),
    )
    .unwrap();
}

pub(crate) fn read_cfg(home: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(home.join(".trace32-agent/config.json")).unwrap())
        .unwrap()
}

pub(crate) fn loaded_cfg(home: &Path) -> Config {
    crate::config::load(&|_| None, home, home).unwrap()
}

pub(crate) fn core(settings: Config) -> Arc<Core> {
    let (tx, _rx) = tokio::sync::mpsc::channel(1024);
    Arc::new(Core::new(settings, tx))
}

/// Core with the event channel kept so tests can assert the published
/// frame sequence.
pub(crate) fn core_with_rx(settings: Config) -> (Arc<Core>, tokio::sync::mpsc::Receiver<Value>) {
    let (tx, rx) = tokio::sync::mpsc::channel(1024);
    (Arc::new(Core::new(settings, tx)), rx)
}

/// `core_with_rx` with an explicit channel capacity.
///
/// 溢出行为只有把队列**填满**才看得见：默认 1024 的容量下，测试发几十条帧永远
/// 碰不到背压。容量必须由测试给，否则「背压不丢帧」这条断言根本没有 teeth。
pub(crate) fn core_with_rx_capacity(
    settings: Config,
    capacity: usize,
) -> (Arc<Core>, tokio::sync::mpsc::Receiver<Value>) {
    let (tx, rx) = tokio::sync::mpsc::channel(capacity);
    (Arc::new(Core::new(settings, tx)), rx)
}

/// 本地 OpenAI 兼容 `/models` 桩：记录请求原文，返回给定状态与 body。
pub(crate) fn spawn_models_server(
    status: &'static str,
    body: &'static str,
    seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) -> (String, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let mut data = Vec::new();
            let mut buf = [0u8; 4096];
            while !data.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => data.extend_from_slice(&buf[..n]),
                }
            }
            seen.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&data).to_string());
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}/v1"), handle)
}
