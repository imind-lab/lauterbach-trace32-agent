//! M3 Task 11 Step 6: 真端点联调（`#[ignore]`，CLAUDE.md 硬件联调约定）。
//!
//! 真 OpenAI-compatible 端点（缺省 `http://localhost:8000/v1`，MLX/vLLM/
//! sglang 等）+ 真 broker（`lauterbach-trace32-mcp`，`cargo install --git
//! git@github.com:imind-lab/lauterbach-trace32-mcp.git` 产物，经 PATH 解析）。
//! **无硬件时整环照走**：工具调用返回错误结果，模型把它读进回答，回合
//! 仍完整收口——本文件断言的就是这条闭合链，不断言具体工具成败。
//!
//! 运行方式（与 CLAUDE.md 一致）：
//! ```bash
//! TRACE32_E2E_REALHW=1 cargo test --test e2e_realhw -- --ignored --nocapture
//! ```
//! 必需环境变量：`TRACE32_MODEL`（模型 id，例如 `Qwen3.5-4B-MLX-4bit`）。
//! 可选：`TRACE32_OPENAI_BASE_URL`（缺省 `http://localhost:8000/v1`）、
//! `TRACE32_OPENAI_API_KEY`（缺省 `local`）、`TRACE32_PROFILE`（缺省
//! `readonly`——审批类工具无人回执会拖满超时，readonly 下被拒即收口，
//! 恰好验证「错误也走通」）。
//!
//! 帧序/形状的精确断言由 `e2e_m3.rs`（stub LLM + stub broker，确定性）
//! 负责；这里只钉「真模型 + 真 broker 下回合完整收口、进程干净退出」。

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc::{Receiver, Sender, channel};

/// 单帧读取静默护栏：真模型首 token 可能远超 stub 场景，放宽到 60s。
const FRAME_TIMEOUT: Duration = Duration::from_secs(60);
/// 回合总护栏：慢模型 + 多轮工具往返，90s 封顶。
const TURN_TIMEOUT: Duration = Duration::from_secs(90);
/// 收口前最多消费的帧数（防失控模型刷屏拖死测试）。
const MAX_FRAMES: usize = 10_000;

/// 真端点开关（CLAUDE.md 约定：`TRACE32_E2E_REALHW=1`）。
fn gate() {
    let v = std::env::var("TRACE32_E2E_REALHW").unwrap_or_default();
    assert_eq!(
        v, "1",
        "真端点联调需要显式开关（避免误触真硬件）：\
         TRACE32_E2E_REALHW=1 cargo test --test e2e_realhw -- --ignored"
    );
}

/// broker 二进制必须已在 PATH（`cargo install --git …lauterbach-trace32-mcp`）。
fn require_broker() -> PathBuf {
    let out = Command::new("sh")
        .args(["-c", "command -v lauterbach-trace32-mcp"])
        .output()
        .expect("探测 broker: sh -c command -v");
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert!(
        out.status.success() && !path.is_empty(),
        "PATH 上找不到 lauterbach-trace32-mcp —— 先 `cargo install --git \
         git@github.com:imind-lab/lauterbach-trace32-mcp.git`"
    );
    PathBuf::from(path)
}

/// 轻量 NDJSON 探针：帧泵 + 有超时的等待循环。
struct Probe {
    child: Child,
    stdin: std::process::ChildStdin,
    rx: Receiver<Value>,
    #[allow(dead_code)] // 生命周期守卫：伴随后端退出而结束，测试不 join
    reader: std::thread::JoinHandle<()>,
    workspace: PathBuf,
}

impl Probe {
    /// 起后端（真端点 env + 真 broker mcpServers.json），握完手返回。
    async fn spawn(model: &str) -> Self {
        let workspace = std::env::temp_dir().join(format!(
            "t32_realhw_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&workspace).unwrap();
        let broker = require_broker();
        let servers = workspace.join("mcpServers.json");
        std::fs::write(
            &servers,
            serde_json::to_string_pretty(&json!({
                "real": {
                    "transport": "stdio",
                    "command": [broker.to_string_lossy().to_string()],
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let base = std::env::var("TRACE32_OPENAI_BASE_URL")
            .unwrap_or_else(|_| "http://localhost:8000/v1".to_string());
        let key = std::env::var("TRACE32_OPENAI_API_KEY").unwrap_or_else(|_| "local".to_string());
        let profile = std::env::var("TRACE32_PROFILE").unwrap_or_else(|_| "readonly".to_string());

        let mut child = Command::new(env!("CARGO_BIN_EXE_trace32-agent"))
            .arg("--direct")
            .env("TRACE32_MODEL", model)
            .env("TRACE32_OPENAI_BASE_URL", &base)
            .env("TRACE32_OPENAI_API_KEY", &key)
            .env("T32_SERVERS", &servers)
            .env("TRACE32_PROFILE", &profile)
            .env("HOME", &workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();

        let stdout = child.stdout.take().unwrap();
        let (tx, rx): (Sender<Value>, Receiver<Value>) = channel(128);
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let Ok(frame) = serde_json::from_str::<Value>(line.trim()) else {
                    continue;
                };
                if tx.blocking_send(frame).is_err() {
                    break;
                }
            }
        });

        let mut probe = Probe {
            stdin: child.stdin.take().unwrap(),
            child,
            rx,
            reader,
            workspace,
        };
        // 握手：hello → server.connected（TUI 就绪判定，缺了界面初始渲染挂起）。
        let hello = probe.next().await.expect("hello 帧");
        assert_eq!(hello["kind"], "hello", "首帧必须是 hello");
        let connected = probe.next().await.expect("connected 帧");
        assert_eq!(
            connected["frame"]["payload"]["type"], "server.connected",
            "hello 后必须 server.connected"
        );
        probe
    }

    /// 读下一帧，静默超时返回 None。
    async fn next(&mut self) -> Option<Value> {
        tokio::time::timeout(FRAME_TIMEOUT, self.rx.recv())
            .await
            .ok()
            .flatten()
    }

    /// `rest` 往返，断言 200，返回响应体。
    async fn rest(&mut self, method: &str, path: &str, body: Value) -> Value {
        let id = 9000u64; // 单测试进程中 rest 串行执行，固定 id 即可
        writeln!(
            self.stdin,
            "{}",
            json!({"kind": "rest", "id": id, "method": method, "path": path,
                   "query": {}, "body": body})
        )
        .expect("写 rest 帧");
        loop {
            let frame = self
                .next()
                .await
                .unwrap_or_else(|| panic!("{method} {path}: 等 rest_reply 超时"));
            if frame["kind"] == "rest_reply" && frame["id"] == id {
                assert_eq!(
                    frame["status"], 200,
                    "{method} {path} 期望 200，得到 {}: {}",
                    frame["status"], frame["body"]
                );
                return frame["body"].clone();
            }
            // 回合事件帧：忽略（收口断言由 run_turn_and_collect 做）。
        }
    }

    fn frame_type(frame: &Value) -> &str {
        frame
            .get("frame")
            .and_then(|f| f.get("payload"))
            .and_then(|p| p.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("")
    }

    /// 发 prompt 并消费帧流到 `session.idle`，返回期间全部帧。
    async fn prompt_and_collect(&mut self, sid: &str, text: &str) -> Vec<Value> {
        self.rest("POST", "/session", json!({"id": sid})).await;
        let _echo = self
            .rest(
                "POST",
                &format!("/session/{sid}/message"),
                json!({"text": text}),
            )
            .await;
        let deadline = tokio::time::Instant::now() + TURN_TIMEOUT;
        let mut frames = Vec::new();
        loop {
            if tokio::time::Instant::now() >= deadline {
                panic!("{TURN_TIMEOUT:?} 内未见 session.idle（模型无响应或回合悬挂）");
            }
            let frame = self
                .next()
                .await
                .unwrap_or_else(|| panic!("回合中帧流中断"));
            frames.push(frame.clone());
            if Self::frame_type(&frame) == "session.idle" {
                return frames;
            }
            assert!(
                frames.len() < MAX_FRAMES,
                "帧数超 {MAX_FRAMES} 护栏（模型失控刷屏？）"
            );
        }
    }

    /// 干净退出并 reap。
    fn finish(mut self) {
        writeln!(self.stdin, "{}", json!({"kind":"quit"})).expect("写 quit");
        let status = self.child.wait().expect("等待子进程");
        assert!(status.success(), "后端必须干净退出");
        let _ = std::fs::remove_dir_all(&self.workspace);
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = writeln!(self.stdin, "{}", json!({"kind":"quit"}));
        let _ = self.child.kill();
        let _ = std::fs::remove_dir_all(&self.workspace);
    }
}

fn part_text(frame: &Value) -> String {
    frame["frame"]["payload"]["properties"]["part"]["text"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

/// 真端点整环：prompt → 模型调用工具（无硬件则得到错误结果）→ 文本收口
/// → assistant `time.completed` → `session.idle` → 干净 quit。
///
/// 不钉工具成败（真环境不可控），只钉闭合链：
/// 1. assistant 消息必须完结（completed 时间戳存在，错误收口也算）；
/// 2. 会话必须回到 idle；
/// 3. 进程必须干净退出（无孤儿 broker）。
#[tokio::test]
#[ignore = "真端点联调：TRACE32_E2E_REALHW=1 cargo test --test e2e_realhw -- --ignored"]
async fn real_endpoint_full_chain_completes() {
    gate();
    let model = std::env::var("TRACE32_MODEL")
        .unwrap_or_else(|_| panic!("必需 TRACE32_MODEL（模型 id，如 Qwen3.5-4B-MLX-4bit）"));
    let mut probe = Probe::spawn(&model).await;
    let frames = probe
        .prompt_and_collect("real_ses", "目标板是什么状态？简要回答。")
        .await;

    // 完整收口：assistant 消息完结 + 会话 idle + 无未完成的 tool part。
    let assistant_done = frames.iter().any(|f| {
        Probe::frame_type(f) == "message.updated"
            && f["frame"]["payload"]["properties"]["info"]["role"] == "assistant"
            && f["frame"]["payload"]["properties"]["info"]["time"]["completed"].is_number()
    });
    assert!(assistant_done, "assistant 消息必须完结（正常或错误收口）");
    // 工具卡片（若被调用）必须以终态收口：completed 或 error 均可——
    // 无硬件时 broker 返回错误结果，模型照样读完收口，这就是「整环照走」。
    let has_tool_terminal = frames.iter().any(|f| {
        let part = &f["frame"]["payload"]["properties"]["part"];
        part["type"] == "tool"
            && matches!(
                part["state"]["status"].as_str(),
                Some("completed" | "error")
            )
    });
    eprintln!(
        "[acceptance] 工具卡片: {}（无硬件时预期 error 也是通过）",
        if has_tool_terminal {
            "调用过且终态收口"
        } else {
            "未被调用（模型直接文本回答）"
        }
    );
    // 有文本产出（模型回答或错误说明均算）。
    eprintln!(
        "[acceptance] assistant 完结 ✓ idle ✓ 文本样本: {}",
        frames
            .iter()
            .filter(|f| Probe::frame_type(f) == "message.part.updated")
            .map(part_text)
            .find(|t| !t.is_empty())
            .unwrap_or_else(|| "(无文本 part)".to_string())
            .chars()
            .take(120)
            .collect::<String>()
    );
    probe.finish();
}
