//! M3 Task 11: full-chain e2e — the real `trace32-agent --direct` binary
//! driven over the NDJSON pipe, with a scripted OpenAI-compatible LLM stub
//! (`tests/stub_llm.rs`) and the stub MCP broker (`examples/stub_mcp`). No
//! hardware, no network beyond loopback.
//!
//! Scenarios (plan Task 11 Step 3):
//! 1. prompt → tool card (running → completed + output block) → final text
//!    → finish contract, in the pinned frame order;
//! 2. approval flow: a protected-address write parks on `permission.asked`,
//!    `once` approves it, `always` memorizes and a later prompt skips the
//!    dialog;
//! 3. rejection: `reject` denies the tool and the turn finishes normally;
//! 4. abort during a slow model response marks the message aborted;
//!    4b. abort during a **cached** (second) turn also stops the adk run (F2);
//! 5. a provider HTTP 500 closes the turn with an `[agent 错误]` part.

// stub_llm.rs 自身带 `#![allow(dead_code)]`（两个消费者各用一半）。
mod stub_llm;

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use stub_llm::{Chunk, ScriptedLlm, ScriptedTurn, SseScript};
use tokio::sync::mpsc::{Receiver, Sender, channel};

const READ_TIMEOUT: Duration = Duration::from_secs(15);

/// The stub broker built with the examples (built before `cargo test` runs
/// integration tests; `cargo test --test x` skips examples — see
/// mcp_registry.rs for the same convention).
fn stub_mcp_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/examples/stub_mcp")
}

fn tool_call(id: &str, name: &str, arguments: &str) -> Chunk {
    Chunk::ToolCall {
        id: id.to_string(),
        name: name.to_string(),
        arguments: arguments.to_string(),
    }
}

/// A running backend: frame pump on a reader thread (real timeout on reads),
/// temp workspace, scripted LLM and the stub broker wired via env.
struct Backend {
    child: Child,
    stdin: std::process::ChildStdin,
    rx: Receiver<Value>,
    /// Frames consumed-but-unmatched by `wait_for`, replayed by `next`.
    /// `rust`: a `rest` round trip can complete before the turn's first event
    /// frames arrive, so unmatched frames must never be dropped — the stage
    /// assertions after it depend on them (a flaky failure under full-suite
    /// load was traced to exactly this).
    pending: VecDeque<Value>,
    /// Kept as a lifecycle guard: the reader thread's JoinHandle is dropped
    /// only when the backend goes away (tests do not join it explicitly).
    #[allow(dead_code)]
    reader: std::thread::JoinHandle<()>,
    /// Kept alive so the scripted LLM server keeps serving until teardown.
    #[allow(dead_code)]
    pub llm: ScriptedLlm,
    workspace: PathBuf,
    next_id: u64,
}

impl Backend {
    async fn spawn(script: SseScript, profile: &str) -> Self {
        let llm = stub_llm::spawn_scripted_llm(script).await;

        // Temp workspace with the mcpServers.json pointing at the stub broker.
        let workspace = std::env::temp_dir().join(format!(
            "t32_e2e_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&workspace).unwrap();
        let servers = workspace.join("mcpServers.json");
        let stub_mcp = stub_mcp_bin();
        assert!(
            stub_mcp.exists(),
            "examples 未构建：先跑全量 `cargo test`（{}）",
            stub_mcp.display()
        );
        std::fs::write(
            &servers,
            serde_json::to_string_pretty(&json!({
                "stub": {
                    "transport": "stdio",
                    "command": [stub_mcp.to_string_lossy().to_string()],
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let mut child = Command::new(env!("CARGO_BIN_EXE_trace32-agent"))
            .arg("--direct")
            .env("TRACE32_MODEL", "probe")
            .env("TRACE32_OPENAI_BASE_URL", format!("http://{}/v1", llm.addr))
            .env("TRACE32_OPENAI_API_KEY", "local")
            .env("T32_SERVERS", &servers)
            .env("TRACE32_PROFILE", profile)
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

        let mut backend = Backend {
            stdin: child.stdin.take().unwrap(),
            child,
            rx,
            pending: VecDeque::new(),
            reader,
            llm,
            workspace,
            next_id: 100,
        };
        // Handshake (IF-1): hello then server.connected.
        let hello = backend.next().await.expect("hello frame");
        assert_eq!(hello["kind"], "hello", "首帧必须是 hello");
        let connected = backend.next().await.expect("connected frame");
        assert_eq!(
            connected["frame"]["payload"]["type"], "server.connected",
            "hello 后必须立即 server.connected"
        );
        backend
    }

    /// Read the next frame, replaying buffered (previously unmatched) frames
    /// first, or fail on timeout.
    ///
    /// Order-sensitive: `wait_for`/`collect_until` must NOT use this for
    /// matching (a lone unmatched pending frame would loop forever: pop →
    /// unmatched → push back → pop …). They scan `pending` in place first and
    /// only fall through to [`Self::next_pipe`].
    async fn next(&mut self) -> Option<Value> {
        if let Some(f) = self.pending.pop_front() {
            return Some(f);
        }
        self.next_pipe().await
    }

    /// Read a raw frame from the pipe (timeouts on silence).
    async fn next_pipe(&mut self) -> Option<Value> {
        tokio::time::timeout(READ_TIMEOUT, self.rx.recv())
            .await
            .ok()
            .flatten()
    }

    fn frame_type(frame: &Value) -> &str {
        frame
            .get("frame")
            .and_then(|f| f.get("payload"))
            .and_then(|p| p.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("")
    }

    fn frame_props(frame: &Value) -> &Value {
        &frame["frame"]["payload"]["properties"]
    }

    /// Read frames until `pred` matches; panics with `label` on timeout.
    ///
    /// Unmatched frames are **buffered** (never dropped) and replayed by
    /// [`Backend::next`], so a fast turn finishing during a `rest` round trip
    /// cannot steal frames from the stage assertions that follow. The pending
    /// queue is scanned in place (match → remove), so an unmatched lone frame
    /// cannot spin: matching falls through to a blocking pipe read.
    async fn wait_for(&mut self, pred: impl Fn(&Value) -> bool, label: &str) -> Value {
        loop {
            if let Some(pos) = self.pending.iter().position(&pred) {
                let frame = self.pending.remove(pos).unwrap();
                if cfg!(debug_assertions) {
                    let t = Self::frame_type(&frame);
                    if t.starts_with("message.part")
                        || t == "session.status"
                        || t == "message.updated"
                        || t == "permission.asked"
                    {
                        eprintln!(
                            "[dbg][{label}] {t} {}",
                            frame["frame"]["payload"]["properties"]
                        );
                    }
                }
                return frame;
            }
            let frame = self
                .next_pipe()
                .await
                .unwrap_or_else(|| panic!("{label}: 帧流超时（后端无输出）"));
            if cfg!(debug_assertions) {
                let t = Self::frame_type(&frame);
                if t.starts_with("message.part")
                    || t == "session.status"
                    || t == "message.updated"
                    || t == "permission.asked"
                {
                    eprintln!(
                        "[dbg][{label}] {t} {}",
                        frame["frame"]["payload"]["properties"]
                    );
                }
            }
            if pred(&frame) {
                return frame;
            }
            self.pending.push_back(frame);
        }
    }

    /// Read frames until `pred` matches, returning **all** frames consumed in
    /// order (the match included). Unlike [`Backend::wait_for`] these frames
    /// are gone from the stream, which is the point: for a leading segment
    /// whose internal order must be asserted (e.g. assistant before working),
    /// collect once and assert on positions.
    ///
    /// Drains `pending` first (keeping arrival order), then blocks on the
    /// pipe — every frame is consumed exactly once, so no spin is possible.
    async fn collect_until(&mut self, pred: impl Fn(&Value) -> bool, label: &str) -> Vec<Value> {
        let mut seen = Vec::new();
        loop {
            let frame = if let Some(f) = self.pending.pop_front() {
                f
            } else {
                self.next_pipe()
                    .await
                    .unwrap_or_else(|| panic!("{label}: 帧流超时（后端无输出）"))
            };
            let hit = pred(&frame);
            seen.push(frame);
            if hit {
                return seen;
            }
        }
    }

    /// A `rest` round trip with a unique id; returns the reply body.
    async fn rest(&mut self, method: &str, path: &str, body: Value, label: &str) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let frame = json!({
            "kind": "rest", "id": id, "method": method, "path": path,
            "query": {}, "body": body,
        });
        writeln!(self.stdin, "{frame}").expect("write rest frame");
        let reply = self
            .wait_for(
                |f| f["kind"] == "rest_reply" && f["id"] == id,
                &format!("{label}: rest_reply {method} {path}"),
            )
            .await;
        assert_eq!(
            reply["status"], 200,
            "{label}: {method} {path} 期望 200，得到 {}: {}",
            reply["status"], reply["body"]
        );
        reply["body"].clone()
    }

    /// Quit cleanly and reap the process.
    fn finish(mut self) {
        writeln!(self.stdin, "{}", json!({"kind":"quit"})).expect("write quit");
        let status = self.child.wait().expect("wait child");
        assert!(status.success(), "后端必须干净退出");
        let _ = std::fs::remove_dir_all(&self.workspace);
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        // Best-effort: don't leave the child running if a test panics.
        let _ = writeln!(self.stdin, "{}", json!({"kind":"quit"}));
        let _ = self.child.kill();
        let _ = std::fs::remove_dir_all(&self.workspace);
    }
}

/// Text of a `message.part.updated` part (empty when not a text part).
fn part_text(frame: &Value) -> String {
    frame["frame"]["payload"]["properties"]["part"]["text"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

fn part_type(frame: &Value) -> &str {
    frame["frame"]["payload"]["properties"]["part"]["type"]
        .as_str()
        .unwrap_or("")
}

fn is_part_event(frame: &Value) -> bool {
    Backend::frame_type(frame) == "message.part.updated"
}

/// Stage-walk one full successful turn: each `wait_for` returns only after
/// the previous stage, so the frame order itself is pinned.
async fn open_session(b: &mut Backend, sid: &str) {
    b.rest("POST", "/session", json!({"id": sid}), "create session")
        .await;
}

async fn prompt(b: &mut Backend, sid: &str, text: &str) {
    let body = b
        .rest(
            "POST",
            &format!("/session/{sid}/message"),
            json!({"text": text}),
            "prompt",
        )
        .await;
    assert_eq!(body["role"], "user", "prompt 回显 user 消息");
}

/// 回合收口尾部：assistant 完结帧 → status idle → session.idle。
///
/// 帧流是**单次消费**的（每个 `wait_for` 丢弃不匹配帧），所以「assistant
/// time.completed」必须与同一帧上的其他检查（如 aborted）合成一个谓词，
/// 见 [`assistant_done`]；这里只等收口尾部，不与任何前置断言抢帧。
async fn wait_idle(b: &mut Backend, sid: &str, label: &str) {
    b.wait_for(
        |f| {
            Backend::frame_type(f) == "session.status"
                && Backend::frame_props(f)["status"]["type"] == "idle"
        },
        &format!("{label}: session.status idle"),
    )
    .await;
    b.wait_for(
        |f| Backend::frame_type(f) == "session.idle" && Backend::frame_props(f)["sessionID"] == sid,
        &format!("{label}: session.idle"),
    )
    .await;
}

/// 等 assistant 消息完结帧（`message.updated` + role=assistant +
/// `time.completed`）。`extra` 是同一帧上的附加检查（如
/// `error.state == "aborted"`）——串行两个 wait_for 盯同一帧会因帧流单次
/// 消费而永远等不到第二个。
async fn assistant_done(b: &mut Backend, label: &str, extra: impl Fn(&Value) -> bool) -> Value {
    b.wait_for(
        |f| {
            Backend::frame_type(f) == "message.updated"
                && f["frame"]["payload"]["properties"]["info"]["role"] == "assistant"
                && f["frame"]["payload"]["properties"]["info"]["time"]["completed"].is_number()
                && extra(f)
        },
        &format!("{label}: assistant time.completed"),
    )
    .await
}

/// 完整收口契约（正常路径）：完结帧 → idle 尾部。
async fn finish_contract(b: &mut Backend, sid: &str, label: &str) {
    assistant_done(b, label, |_| true).await;
    wait_idle(b, sid, label).await;
}

// ------------------------------------------------------------- 场景 1

/// 轮1 tool_call(get_state) → 轮2 text。帧序：
/// working → assistant → ⏳ 占位 → 🤔 → tool running → completed + 输出块
/// → 终文本 → 收口契约。
#[tokio::test]
async fn prompt_drives_tool_card_to_completion() {
    let script = SseScript {
        turns: vec![
            ScriptedTurn {
                chunks: vec![
                    tool_call("call_get", "get_state", "{}"),
                    Chunk::Finish("tool_calls"),
                ],
            },
            ScriptedTurn {
                chunks: vec![
                    Chunk::Text("目标已停止，状态读取正常。"),
                    Chunk::Finish("stop"),
                ],
            },
        ],
    };
    let mut b = Backend::spawn(script, "full").await;
    open_session(&mut b, "ses_a").await;
    prompt(&mut b, "ses_a", "读一下状态").await; // 触发第一回合

    // 前导段（assistant → working → ⏳ 占位）一次收集后做位置断言：
    // 先建 assistant 消息再置 working，顺序不能反。
    // collect_until 保留全部前导帧，跨帧顺序在此钉死（wait_for 单帧配对
    // 无法表达「先于」关系）。
    let is_assistant = |f: &Value| {
        Backend::frame_type(f) == "message.updated"
            && f["frame"]["payload"]["properties"]["info"]["role"] == "assistant"
    };
    let is_working = |f: &Value| {
        Backend::frame_type(f) == "session.status"
            && Backend::frame_props(f)["status"]["type"] == "working"
    };
    let seen = b
        .collect_until(
            |f| is_part_event(f) && part_text(f).starts_with('⏳'),
            "占位 ⏳",
        )
        .await;
    let a = seen
        .iter()
        .position(is_assistant)
        .expect("前导段必须含 assistant message.updated");
    let w = seen
        .iter()
        .position(is_working)
        .expect("前导段必须含 working");
    assert!(a < w, "assistant 消息必须先于 working");

    // 阶段序严格推进（每个 wait_for 都在上一阶段之后返回）。
    b.wait_for(
        |f| is_part_event(f) && part_text(f).starts_with('🤔'),
        "占位 🤔",
    )
    .await;
    b.wait_for(
        |f| {
            is_part_event(f)
                && part_type(f) == "tool"
                && f["frame"]["payload"]["properties"]["part"]["tool"] == " get_state"
                && f["frame"]["payload"]["properties"]["part"]["state"]["status"] == "running"
        },
        "tool running",
    )
    .await;
    b.wait_for(
        |f| {
            is_part_event(f)
                && part_type(f) == "tool"
                && f["frame"]["payload"]["properties"]["part"]["state"]["status"] == "completed"
        },
        "tool completed",
    )
    .await;
    // 输出块：独立 fenced text part，插在工具 part 之后。
    b.wait_for(
        |f| is_part_event(f) && part_text(f).starts_with("```"),
        "tool 输出块",
    )
    .await;
    b.wait_for(
        |f| is_part_event(f) && part_text(f).contains("目标已停止"),
        "最终文本",
    )
    .await;
    prompt(&mut b, "ses_a", "继续").await; // 触发回合（上面的断言是后台回合的事件）
    finish_contract(&mut b, "ses_a", "场景 1").await;

    b.finish();
}

// ------------------------------------------------------------- 场景 2

/// 三次 prompt：once 批准 → always 永久记忆 → 第三次不再弹窗直接执行。
#[tokio::test]
async fn approval_flow_once_and_always() {
    let script = SseScript {
        turns: vec![
            // 0: once
            ScriptedTurn {
                chunks: vec![
                    tool_call(
                        "call_w1",
                        "write_memory_typed",
                        r#"{"address":"D:0x08000000","type":1}"#,
                    ),
                    Chunk::Finish("tool_calls"),
                ],
            },
            ScriptedTurn {
                chunks: vec![
                    Chunk::Text("已批准写入 Flash 保护区。"),
                    Chunk::Finish("stop"),
                ],
            },
            // 2: always
            ScriptedTurn {
                chunks: vec![
                    tool_call(
                        "call_w2",
                        "write_memory_typed",
                        r#"{"address":"D:0x08000000","type":1}"#,
                    ),
                    Chunk::Finish("tool_calls"),
                ],
            },
            ScriptedTurn {
                chunks: vec![
                    Chunk::Text("已记住，下一次不再询问。"),
                    Chunk::Finish("stop"),
                ],
            },
            // 4: 记忆生效 — 直接执行
            ScriptedTurn {
                chunks: vec![
                    tool_call(
                        "call_w3",
                        "write_memory_typed",
                        r#"{"address":"D:0x08000000","type":1}"#,
                    ),
                    Chunk::Finish("tool_calls"),
                ],
            },
            ScriptedTurn {
                chunks: vec![Chunk::Text("第三次直接写。"), Chunk::Finish("stop")],
            },
            // 兜底：文本收尾（越界钳制到最后一轮）
            ScriptedTurn {
                chunks: vec![Chunk::Text("收尾。"), Chunk::Finish("stop")],
            },
        ],
    };
    let mut b = Backend::spawn(script, "full").await;
    open_session(&mut b, "ses_b").await;

    // --- 第一次：once ---
    prompt(&mut b, "ses_b", "写 Flash 保护区").await;
    let asked = b
        .wait_for(
            |f| {
                Backend::frame_type(f) == "permission.asked"
                    && Backend::frame_props(f)["permission"] == "write_memory_typed"
            },
            "permission.asked(once)",
        )
        .await;
    let rid = Backend::frame_props(&asked)["id"]
        .as_str()
        .expect("rid")
        .to_string();
    assert!(rid.starts_with("per_"), "审批 id 必须 per_ 前缀");
    assert_eq!(Backend::frame_props(&asked)["sessionID"], "ses_b");
    b.rest(
        "POST",
        &format!("/permission/{rid}/reply"),
        json!({"reply":"once"}),
        "reply once",
    )
    .await;
    // 工具执行并收口。
    b.wait_for(
        |f| {
            is_part_event(f)
                && part_type(f) == "tool"
                && f["frame"]["payload"]["properties"]["part"]["state"]["status"] == "completed"
        },
        "once: tool completed",
    )
    .await;
    b.wait_for(
        |f| is_part_event(f) && part_text(f).contains("已批准写入"),
        "once: 最终文本",
    )
    .await;
    finish_contract(&mut b, "ses_b", "once").await;

    // --- 第二次：always ---
    prompt(&mut b, "ses_b", "再写一次").await;
    let asked = b
        .wait_for(
            |f| {
                Backend::frame_type(f) == "permission.asked"
                    && Backend::frame_props(f)["permission"] == "write_memory_typed"
            },
            "permission.asked(always)",
        )
        .await;
    let rid = Backend::frame_props(&asked)["id"]
        .as_str()
        .expect("rid")
        .to_string();
    b.rest(
        "POST",
        &format!("/permission/{rid}/reply"),
        json!({"reply":"always"}),
        "reply always",
    )
    .await;
    b.wait_for(
        |f| is_part_event(f) && part_text(f).contains("已记住"),
        "always: 最终文本",
    )
    .await;
    finish_contract(&mut b, "ses_b", "always").await;

    // --- 第三次：记忆生效，不再弹窗 ---
    prompt(&mut b, "ses_b", "第三次写").await;
    // 全程监视到收口：不得出现 permission.asked，且工具必须直接跑完。
    // 不能用 wait_for(tool completed) 前置——若实现有 bug 弹了窗，asked 帧
    // 会被它吞掉造成假阴性；必须在一轮循环里同时收集两个信号。
    let mut saw_asked = false;
    let mut saw_completed_tool = false;
    loop {
        let frame = b
            .next()
            .await
            .unwrap_or_else(|| panic!("memorized: 帧流超时"));
        if Backend::frame_type(&frame) == "permission.asked" {
            saw_asked = true;
        }
        if is_part_event(&frame)
            && part_type(&frame) == "tool"
            && frame["frame"]["payload"]["properties"]["part"]["state"]["status"] == "completed"
        {
            saw_completed_tool = true;
        }
        if Backend::frame_type(&frame) == "session.idle" {
            break;
        }
    }
    assert!(saw_completed_tool, "记忆生效后工具必须直接执行完成");
    assert!(!saw_asked, "always 记忆后不得再弹审批");
    b.finish();
}

// ------------------------------------------------------------- 场景 3

/// reject：工具被拒（不执行），模型另寻只读路径，回合正常收口。
#[tokio::test]
async fn rejection_flow_model_reroutes() {
    let script = SseScript {
        turns: vec![
            ScriptedTurn {
                chunks: vec![
                    tool_call(
                        "call_r1",
                        "write_memory_typed",
                        r#"{"address":"D:0x08000000","type":1}"#,
                    ),
                    Chunk::Finish("tool_calls"),
                ],
            },
            ScriptedTurn {
                chunks: vec![
                    Chunk::Text("写保护区被拒绝，改为只读检查：读 0x08000000。"),
                    Chunk::Finish("stop"),
                ],
            },
            ScriptedTurn {
                chunks: vec![Chunk::Text("收尾。"), Chunk::Finish("stop")],
            },
        ],
    };
    let mut b = Backend::spawn(script, "full").await;
    open_session(&mut b, "ses_c").await;

    prompt(&mut b, "ses_c", "试着写 Flash").await;
    let asked = b
        .wait_for(
            |f| {
                Backend::frame_type(f) == "permission.asked"
                    && Backend::frame_props(f)["permission"] == "write_memory_typed"
            },
            "permission.asked(reject)",
        )
        .await;
    let rid = Backend::frame_props(&asked)["id"]
        .as_str()
        .expect("rid")
        .to_string();
    b.rest(
        "POST",
        &format!("/permission/{rid}/reply"),
        json!({"reply":"reject"}),
        "reply reject",
    )
    .await;
    // 工具卡片仍会收口（adk 用 NotRun answer 回答模型），但最终文本改走只读。
    b.wait_for(
        |f| is_part_event(f) && part_text(f).contains("改为只读检查"),
        "reject: 模型改路后的文本",
    )
    .await;
    finish_contract(&mut b, "ses_c", "reject").await;
    b.finish();
}

// ------------------------------------------------------------- 场景 4

/// abort：模型响应被拖慢 800ms，回合中 abort → 立即 aborted:true，
/// 消息标记 aborted 并完整收口。
#[tokio::test]
async fn abort_during_slow_turn_marks_aborted() {
    let script = SseScript {
        turns: vec![
            ScriptedTurn {
                chunks: vec![
                    Chunk::Slow(800),
                    Chunk::Text("太慢了"),
                    Chunk::Finish("stop"),
                ],
            },
            ScriptedTurn {
                chunks: vec![Chunk::Text("收尾。"), Chunk::Finish("stop")],
            },
        ],
    };
    let mut b = Backend::spawn(script, "full").await;
    open_session(&mut b, "ses_d").await;

    prompt(&mut b, "ses_d", "慢慢回答").await;
    // 等回合进入 model wait（🤔 已发）。
    b.wait_for(
        |f| is_part_event(f) && part_text(f).starts_with('🤔'),
        "abort: 占位 🤔",
    )
    .await;
    let body = b
        .rest("POST", "/session/ses_d/abort", json!({}), "abort")
        .await;
    assert_eq!(body["aborted"], true, "有在飞回合必须立即回 aborted:true");

    // 取消收口：⏹ 文本 + aborted 完结帧（completed 与 error.state 在同一
    // 帧上，必须合成一个谓词——帧流单次消费）+ 收口尾部。
    b.wait_for(
        |f| is_part_event(f) && part_text(f).contains("⏹ 已取消"),
        "abort: 已取消文本",
    )
    .await;
    assistant_done(&mut b, "abort", |f| {
        f["frame"]["payload"]["properties"]["info"]["error"]["state"] == "aborted"
    })
    .await;
    wait_idle(&mut b, "ses_d", "abort").await;
    b.finish();
}

/// F2 契约测试：缓存命中的第二轮，abort 必须**停住回合**并完整收口，且
/// **不得再发任何模型请求或工具调用**。
///
/// **这条测试钉不住「adk 侧令牌陈旧」这个 bug 本身**（2026-12-29 实测定论）：
/// 改前实测与改后一样停在 3 个请求 —— 因为 abort 一旦触发，`run_turn` 的
/// `select!` 走取消分支后**丢弃 adk 的 `EventStream`**，runner 的惰性流随之
/// 停止拉取，在飞的 agent 执行在下一个 poll 边界停下，与令牌新旧无关。也就是说
/// 「停不住时下一个模型请求照常发出」这条前提在本编排里**不成立**：即使只取消
/// 在飞回合令牌（改前行为），adk run 也会被流丢弃顺带停住。brief 要求「说不清
/// 就明说并钉最接近的不变量」—— 这条测试钉的不变量是：**缓存命中轮的 abort
/// 停住回合、完整收口、零续跑请求、零续跑工具调用**（任何编排下都必须成立）。
/// 真正钉住根令牌不变量的是单元测试
/// `src/agent/events/runtime/tests.rs::cached_turn_cancel_semantics_use_session_root_token`
/// （其中「根令牌不被回合取消波及」一条在改前是红的），以及 F2 修复本身
/// （`Runner::interrupt` + 会话根令牌，是「不停流丢弃、继续排空」的宿主与
/// durable/steering 路径上唯一正确的取消方式）。
///
/// **收口断言为什么不能只等 `⏹ 已取消`**（2026-12-29 定因，修掉一条 ~1/5 的
/// 竞态）：`session_abort` 同时取消两层 —— 我们的在飞回合令牌（`running_cancel`）
/// 与 adk 侧那一轮的 child（`Runner::interrupt`）。`run_turn` 消费循环的
/// `select!` 因此有**两条都合法**的收尾路径：
///
/// - **令牌分支**：`tok.cancelled()` 先就绪 → `finish_cancelled` 发
///   `⏹ 已取消` + `error.state = "aborted"` + idle；
/// - **排空分支**：adk 的 child 先被取消，在飞工具立刻以
///   `outcome_unknown` 收口并发出终帧 → `es.next()` 先就绪 → 循环把这张
///   aborted 工具卡片 + 终帧发完，流自然结束 → 走 `finish_contract`
///   （**没有** `⏹` 文本、**没有** `error.state`）。
///
/// 改前这里只等 `⏹`，于是「排空分支」赢的那些次直接烧到 15 s 帧超时。两条路径
/// 都满足 F2 的不变量（回合停住、零续跑），所以断言改成接受两者之一，再各自
/// 校验自己那条的完整收口 —— 断言强度不降，只是不再钉一条**不保证**的帧序。
///
/// 脚本（工具轮与文本轮分开 —— 混在一轮里 adk 会循环，见 `stub_llm` 的唯一
/// call id）：轮1 `get_state` + 终文本；轮2 起 `get_slow_state`（`get_` 前缀
/// → Read，全档位放行）sleep 3000ms，abort 打在这个「工具在飞、应答还没回、
/// 应答完成后必发续跑请求」的窗口里。
///
/// 断言的钉法是「请求计数 + 工具计数」两条：
/// - **请求数 ≤ 3**：abort 时轮2 的模型请求（索引 2，即索要 `get_slow_state`
///   的那次）已被桩应答（慢工具是在那次应答之后才进 stub broker 的），所以
///   「恰好停住」= 3；停不住则续跑请求（索引 3，钳制轮 `Chunk::Slow(400)`）
///   到达，计数 ≥ 4。
/// - **`get_slow_state` 恰 1 次**：每轮至多一次 —— 停不住时慢工具做完后续跑
///   循环会再次索要它。
#[tokio::test]
async fn cancel_during_cached_turn_stops_run() {
    let mut b = Backend::spawn(cached_abort_script(), "readonly").await;
    open_session(&mut b, "ses_f").await;

    // 轮1：工具卡片 + 终文本，完整收口（runtime 在这一轮建好并进缓存）。
    prompt(&mut b, "ses_f", "第一回合").await;
    b.wait_for(
        |f| {
            is_part_event(f)
                && part_type(f) == "tool"
                && f["frame"]["payload"]["properties"]["part"]["tool"] == " get_state"
        },
        "轮1: 工具卡片",
    )
    .await;
    b.wait_for(
        |f| is_part_event(f) && part_text(f).contains("第一回合完成"),
        "轮1: 终文本",
    )
    .await;
    finish_contract(&mut b, "ses_f", "轮1").await;

    // 轮2：**缓存命中**（同一会话、同一模型）。等占位 🤔 —— 轮2 的模型请求
    // 已发出并应答了工具调用，此刻 `get_slow_state` 正在 3 s 睡眠里。
    //
    // 谓词必须带「这条就是本轮那张工具卡片」两个条件，不能只看 `status ==
    // "running"`：`wait_for` 从不丢帧（不匹配就存回 `pending`），所以轮1 那张
    // **已完成**的卡片会被反复重查；一旦只按 status 匹配，「排空分支」赢的那次
    // abort 会在轮2 的卡片到达之前就命中轮1 的 completed 帧，abort 于是打在
    // 空闲会话上（`aborted:false`），下面的断言全部失去意义。
    //
    // `status == "running"` 同时把 abort 钉进「工具在飞、应答未回」的窗口：
    // 这张卡片一旦发出，慢工具就已经在 3 s 睡眠里了。
    prompt(&mut b, "ses_f", "第二回合").await;
    b.wait_for(
        |f| is_part_event(f) && part_text(f).starts_with('🤔'),
        "轮2: 占位 🤔",
    )
    .await;
    let running = b
        .wait_for(
            |f| {
                is_part_event(f)
                    && part_type(f) == "tool"
                    && f["frame"]["payload"]["properties"]["part"]["tool"] == " get_slow_state"
                    && f["frame"]["payload"]["properties"]["part"]["state"]["status"] == "running"
            },
            "轮2: 慢工具 running",
        )
        .await;
    let running_msg = running["frame"]["payload"]["properties"]["part"]["messageID"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let body = b
        .rest("POST", "/session/ses_f/abort", json!({}), "abort 轮2")
        .await;
    assert_eq!(body["aborted"], true, "有在飞回合必须立即回 aborted:true");

    // 收口：两条都合法的路径（见上面 doc comment），各自校验完整收口。
    let via = abort_closeout(&mut b, &running_msg, "abort-cached").await;
    wait_idle(&mut b, "ses_f", "abort-cached").await;

    // 给足时间让「如果取消没停住 adk run」的续跑发生：慢工具还要睡约 2.5s，
    // 睡醒后续跑请求立即到达端点。等一个明显超过该窗口的时长。
    tokio::time::sleep(Duration::from_millis(4000)).await;
    let requests = b.llm.requests.load(std::sync::atomic::Ordering::SeqCst);
    let tools = b.llm.tool_calls.lock().unwrap().clone();
    assert!(
        requests <= 3,
        "缓存命中轮的 abort 必须停住回合：慢工具应答完成后的续跑模型请求不得发出 \
         （已发请求 {requests} 个，上限 3 = 轮1 两次 + 轮2 索要慢工具一次；工具序列 {tools:?}）"
    );
    assert_eq!(
        requests, 3,
        "abort 时轮2 索要慢工具的请求已被应答，停住的 run 恰好停在 {requests} 个请求（工具序列 {tools:?}）"
    );
    assert_eq!(
        tools.iter().filter(|t| *t == "get_slow_state").count(),
        1,
        "慢工具每轮至多一次：abort 后不得再发生工具调用（实际 {tools:?}）"
    );
    // 收口路径**只记录不断言** —— 断言哪条赢就是把竞态重新钉回去。走到其中
    // 一条由 `abort_closeout` 的 `wait_for` 保证（命中不了直接 panic）。
    let _via = via;
    b.finish();
}

/// abort 走的是哪条收口路径。两条都合法（定因见
/// [`cancel_during_cached_turn_stops_run`] 的 doc comment）。
enum AbortCloseout {
    /// `⏹ 已取消` 文本先到：`finish_cancelled` 还打了 `error.state = "aborted"`。
    Token,
    /// 在飞工具先以 `outcome_unknown` 收口：流自然结束走 `finish_contract`，
    /// **没有** `error.state`。
    Drained,
}

/// abort 后的收口校验，**两条都合法**的路径二选一。
///
/// - [`AbortCloseout::Token`]：`⏹ 已取消` 文本 part 先到；
/// - [`AbortCloseout::Drained`]：在飞工具先以 `outcome_unknown` 收口 —— 本轮
///   那张卡片（`messageID == running_msg`）被改成 `completed` 且 output 带
///   `outcome_unknown`。
///
/// 两条都必须以 `message.updated`（assistant `time.completed`）收尾，这里统一
/// 校验；idle 尾部由调用方的 [`wait_idle`] 接着校验。返回值是走的那条，**只
/// 记录不断言** —— 断言哪条赢就是把竞态重新钉回去。
///
/// `running_msg` 用来把「本轮那张卡片」与轮1 的卡片分开：`wait_for` 不丢帧，
/// 轮1 的 completed 卡片一直在 `pending` 里，不加这个条件就会先命中它。
async fn abort_closeout(b: &mut Backend, running_msg: &str, label: &str) -> AbortCloseout {
    // `⏹` 只在令牌分支出现；排空分支等不到它，但会等得到被取消的那张卡片。
    // 两个谓词合成一次扫描，谁先到就算谁 —— 不能串行两个 wait_for：帧流单次
    // 消费，第二个会永远等不到第一个吞掉的那帧。
    let stop = b
        .wait_for(
            |f| {
                if is_part_event(f) && part_text(f).contains("⏹ 已取消") {
                    return true;
                }
                is_part_event(f)
                    && part_type(f) == "tool"
                    && f["frame"]["payload"]["properties"]["part"]["messageID"] == running_msg
                    && f["frame"]["payload"]["properties"]["part"]["state"]["status"] == "completed"
                    && f["frame"]["payload"]["properties"]["part"]["state"]["output"]
                        .as_str()
                        .is_some_and(|o| o.contains("outcome_unknown"))
            },
            &format!("{label}: abort 收口（⏹ 文本 或 被取消的工具卡片）"),
        )
        .await;
    let via = if is_part_event(&stop) && part_text(&stop).contains("⏹ 已取消") {
        AbortCloseout::Token
    } else {
        AbortCloseout::Drained
    };

    // 两条路径共同的尾部：assistant 完结帧（`time.completed`）。令牌分支再多
    // 一条 `error.state = "aborted"`；排空分支按定义没有它，所以这一条只能
    // 在令牌分支上断言。
    assistant_done(b, label, |f| match via {
        AbortCloseout::Token => {
            f["frame"]["payload"]["properties"]["info"]["error"]["state"] == "aborted"
        }
        AbortCloseout::Drained => true,
    })
    .await;
    via
}

/// 轮1 `get_state` + 续跑文本；轮2 `get_slow_state`（3 s，abort 窗口）+
/// 续跑文本。越界钳制到最后一轮，所以轮2 若被取消停不住而继续循环，钳制
/// 轮还会再发请求 —— 请求计数超过 3 正是断言要抓的。
fn cached_abort_script() -> SseScript {
    SseScript {
        turns: vec![
            ScriptedTurn {
                chunks: vec![
                    tool_call("call_st", "get_state", "{}"),
                    Chunk::Finish("tool_calls"),
                ],
            },
            ScriptedTurn {
                chunks: vec![Chunk::Text("第一回合完成。"), Chunk::Finish("stop")],
            },
            ScriptedTurn {
                chunks: vec![
                    tool_call("call_slow", "get_slow_state", r#"{"ms":3000}"#),
                    Chunk::Finish("tool_calls"),
                ],
            },
            ScriptedTurn {
                chunks: vec![
                    Chunk::Slow(400),
                    Chunk::Text("收尾。"),
                    Chunk::Finish("stop"),
                ],
            },
        ],
    }
}

// ------------------------------------------------------------- 场景 5

/// provider 500：回合以 [agent 错误] part（error=true）收口。
#[tokio::test]
async fn llm_error_closes_turn_with_error_part() {
    let script = SseScript {
        turns: vec![ScriptedTurn {
            chunks: vec![Chunk::Error],
        }],
    };
    let mut b = Backend::spawn(script, "full").await;
    open_session(&mut b, "ses_e").await;

    prompt(&mut b, "ses_e", "触发错误").await;
    b.wait_for(
        |f| {
            is_part_event(f)
                && part_type(f) == "text"
                && part_text(f).contains("[agent 错误]")
                && f["frame"]["payload"]["properties"]["part"]["error"] == true
        },
        "llm error part",
    )
    .await;
    finish_contract(&mut b, "ses_e", "llm error").await;
    b.finish();
}
