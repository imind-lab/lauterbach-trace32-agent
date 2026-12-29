//! 回合编排的测试（Backend Modularization Task 4：从 `agent/turn.rs` 的
//! `mod tests` 搬出，断言逐字不变）。
//!
//! 这六个分支此前只能靠 spawn 子进程跑 e2e 触达；`TurnRuntime` 接缝把它们变成
//! 单进程可断言的：装配失败 / 流中途错误 / 装配期取消 / id 转换失败 /
//! 正常回合的完整 part 序列 / 编排接线（ensure → set_session → run）。

use super::*;
use crate::agent::testing::{FakeRuntime, RecordingRuntime, RunFailingRuntime, e2e_shape::*};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

/// 隔离 home + 隔离 `mcpServers.json`：「runtime 装配失败」这条分支的原因
/// 必须可复现，而不是取决于开发者机器上有没有装 broker。
/// 返回 `(home, core, 帧接收端)` —— 断言要看帧，所以通道必须交给测试。
fn tmp(tag: &str, config: Value, mcp: Value) -> (PathBuf, Arc<Core>, Frames) {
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
struct Frames(tokio::sync::mpsc::Receiver<Value>);

impl Frames {
    /// 收到 `pred` 命中的帧为止。行数护栏防挂死：「等不到」必须是显式失败。
    async fn wait_for(&mut self, pred: impl Fn(&Value) -> bool, what: &str) -> Value {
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

const MAX_FRAMES: usize = 400;

fn frame_type(f: &Value) -> &str {
    f["frame"]["payload"]["type"].as_str().unwrap_or("")
}

fn part_of(f: &Value) -> Value {
    f["frame"]["payload"]["properties"]["part"].clone()
}

fn part_text(p: &Value) -> String {
    p["text"].as_str().unwrap_or("").to_string()
}

/// 一条会话 + 在飞回合令牌（`session_prompt` spawn 回合前的两个动作）。
fn open_session(core: &Arc<Core>, sid: &str) {
    core.session_ensure(sid, || crate::direct::shape::make_session(Some(sid), None));
    core.running_insert(sid, CancellationToken::new());
}

/// 配好模型的 config（`mcp` 段由调用方给，用来制造装配失败）。
fn cfg_with_mcp(mcp: Value) -> Value {
    json!({ "model": "probe", "mcp": mcp })
}

/// 空 mcp 配置：`connect_servers` 拿到空表 → 不连任何东西 → 装配成功。
fn empty_mcp() -> Value {
    json!({})
}

/// 装配失败：`mcpServers.json` 里一条 stdio server 指向不存在的二进制。
fn broken_mcp() -> Value {
    json!({ "bad": { "transport": "stdio", "command": ["/nonexistent/t32-broker"] } })
}

// ---------------------------------------------------------- 分支 ①

/// runtime 装配失败（接缝 `ensure` 的 `Err`）→ ❌ part（`error: true`）+
/// 收口契约，回合不挂死。这条与
/// `tests/direct_protocol.rs::startup_failure_closes_turn_cleanly` 是同一个
/// 契约，这里在一个进程内断言（不必 spawn 子进程），而且走的是**真实的**
/// `ensure_runtime`：`mcpServers.json` 里一条 stdio server 指向不存在的
/// 二进制，失败原因不取决于开发者机器上有没有装 broker。
///
/// 覆盖 brief Step 4 的分支 ①（runtime 装配失败）与 ②（adk 会话建立失败）
/// 的**同一处错误处理**：接缝把两者收敛成 `ensure` 的一个 `Err`，所以一条
/// 断言同时钉住两条分支的收口形状。
#[tokio::test]
async fn runtime_assembly_failure_marks_placeholder_and_finishes() {
    let (_dir, core, mut frames) = tmp("asm", cfg_with_mcp(broken_mcp()), broken_mcp());
    let sid = "ses_asm";
    open_session(&core, sid);

    // 用生产接缝（而不是假件）：这样 `ensure` 的 `Err` 真的来自
    // `ensure_runtime` 的 `connect_servers`，而不是假件里写死的字符串。
    let rt = AgentRuntimeSeam::new(core.clone());
    run_turn(Arc::new(rt), core.clone(), sid.to_string(), "hi".into()).await;

    let bad = frames
        .wait_for(
            |f| {
                frame_type(f) == "message.part.updated"
                    && part_of(f)["text"]
                        .as_str()
                        .is_some_and(|t| t.starts_with('❌'))
                    && part_of(f)["error"] == true
            },
            "❌ 启动失败 part",
        )
        .await;
    let text = part_text(&part_of(&bad));
    assert!(
        text.starts_with("❌ agent 启动失败："),
        "全角冒号必须在：{text}"
    );
    assert!(text.contains("bad"), "server 名要带出来：{text}");
    assert!(text.contains("拉起子进程失败"), "失败原因要带出来：{text}");

    // 收口契约：assistant 完结帧 + session.idle。
    frames
        .wait_for(
            |f| {
                frame_type(f) == "message.updated"
                    && f["frame"]["payload"]["properties"]["info"]["role"] == "assistant"
                    && f["frame"]["payload"]["properties"]["info"]["time"]["completed"].is_number()
            },
            "assistant time.completed",
        )
        .await;
    frames
        .wait_for(
            |f| {
                frame_type(f) == "session.idle"
                    && f["frame"]["payload"]["properties"]["sessionID"] == sid
            },
            "session.idle",
        )
        .await;
    // 在飞回合条目已摘除（`run_turn` 的收尾）。
    assert_eq!(core.running_len(), 0, "回合收尾必须摘除 running 条目");
}

// ---------------------------------------------------------- 分支 ④

/// 模型流中途错误 → `\n[agent 错误] {err}` part（`error: true`）+ 收口契约。
/// 这是 `tests/e2e_m3.rs` 场景 5（provider HTTP 500）的进程内版本。
#[tokio::test]
async fn stream_error_marks_part_and_finishes() {
    let (_dir, core, mut frames) = tmp("err", cfg_with_mcp(empty_mcp()), empty_mcp());
    let sid = "ses_err";
    open_session(&core, sid);

    // 第一个事件正常、第二个注入错误：前半段的内容必须已经发出去。
    let rt = FakeRuntime::new()
        .with_events(vec![
            FakeRuntime::text_event("前半段"),
            FakeRuntime::text_event("不会到达"),
        ])
        .with_error_at(1);
    run_turn(Arc::new(rt), core.clone(), sid.to_string(), "hi".into()).await;

    // **合并语义（改前既有，非本次引入）**：`PartStream::add` 对相邻 text
    // part 就地合并，而合并分支只写 `text`、不写 `error`
    // （`translate/mod.rs:314` 的 `last["text"] = ..`）。所以错误文本与前文
    // 合并进同一个 part 时，`error: true` 标记会丢。
    // `tests/e2e_m3.rs` 场景 5 断言得到 `error == true`，是因为那条回合里错误
    // 是**第一个** part（没有可合并的前驱）。这条单测按真实行为断言，并把它
    // 钉住：将来若有人修合并路径的 error 丢失，这条会红，是显式的行为变更
    // 记录点。
    let bad = frames
        .wait_for(
            |f| {
                frame_type(f) == "message.part.updated"
                    && part_text(&part_of(f)).contains("[agent 错误]")
            },
            "[agent 错误] 文本",
        )
        .await;
    let text = part_text(&part_of(&bad));
    assert!(text.contains("前半段"), "错误前的内容必须已发出：{text}");
    assert!(
        text.contains("\n[agent 错误] model.internal: 模型流中途错误"),
        "错误文本逐字节（前导换行 + adk Display 形状）：{text:?}"
    );
    assert!(
        part_of(&bad).get("error").is_none(),
        "合并路径丢掉 error 标记（改前既有行为，见上方注释）"
    );

    frames
        .wait_for(
            |f| {
                frame_type(f) == "session.idle"
                    && f["frame"]["payload"]["properties"]["sessionID"] == sid
            },
            "session.idle",
        )
        .await;
    assert_eq!(core.running_len(), 0);
}

// ---------------------------------------------------------- 分支 ⑤

/// 令牌在装配期被取消 → 走 `finish_cancelled`（⏹ 文本 + `error.state =
/// "aborted"`），**不碰模型**。
#[tokio::test]
async fn cancel_during_assembly_finishes_aborted_without_model() {
    let (_dir, core, mut frames) = tmp("cancel", cfg_with_mcp(empty_mcp()), empty_mcp());
    let sid = "ses_cancel";
    open_session(&core, sid);

    // 令牌先取消：`run_turn` 取到的就是已取消的令牌，装配完成后立刻走
    // `finish_cancelled`，`rt.run` 永不被调用。
    core.running_token(sid).unwrap().cancel();

    let rt = FakeRuntime::new().with_events(vec![FakeRuntime::text_event("不该到达")]);
    run_turn(Arc::new(rt), core.clone(), sid.to_string(), "hi".into()).await;

    frames
        .wait_for(
            |f| {
                frame_type(f) == "message.part.updated"
                    && part_text(&part_of(f)).contains("⏹ 已取消")
            },
            "⏹ 已取消文本",
        )
        .await;
    let done = frames
        .wait_for(
            |f| {
                frame_type(f) == "message.updated"
                    && f["frame"]["payload"]["properties"]["info"]["role"] == "assistant"
                    && f["frame"]["payload"]["properties"]["info"]["error"]["state"] == "aborted"
            },
            "aborted 完结帧",
        )
        .await;
    assert_eq!(
        done["frame"]["payload"]["properties"]["info"]["error"]["message"],
        "用户中止执行"
    );
    assert_eq!(core.running_len(), 0);
}

// ---------------------------------------------------------- 正常路径

/// 正常路径：假件的事件经编排变成 e2e 钉住的 part 形状（工具卡片 →
/// completed + 输出块 → 终文本），最后走收口契约。
#[tokio::test]
async fn normal_turn_produces_e2e_shaped_part_sequence() {
    let (_dir, core, mut frames) = tmp("shape", cfg_with_mcp(empty_mcp()), empty_mcp());
    let sid = "ses_shape";
    open_session(&core, sid);

    let rt = FakeRuntime::new().with_events(vec![
        FakeRuntime::call_event("call_get", TOOL_NAME, json!({})),
        FakeRuntime::response_event("call_get", TOOL_NAME, json!(2)),
        FakeRuntime::text_event(FINAL_TEXT),
    ]);
    run_turn(
        Arc::new(rt),
        core.clone(),
        sid.to_string(),
        "读一下状态".into(),
    )
    .await;

    // 工具卡片 running。
    frames
        .wait_for(
            |f| {
                frame_type(f) == "message.part.updated"
                    && part_of(f)["type"] == "tool"
                    && part_of(f)["tool"] == TOOL_LABEL
                    && part_of(f)["state"]["status"] == STATUS_RUNNING
            },
            "tool running",
        )
        .await;
    // 工具 completed（同一 part 被 `update_part` 再发一次）。
    frames
        .wait_for(
            |f| {
                frame_type(f) == "message.part.updated"
                    && part_of(f)["type"] == "tool"
                    && part_of(f)["state"]["status"] == STATUS_COMPLETED
                    && part_of(f)["state"]["output"] == OUTPUT
                    && part_of(f)["state"]["title"] == TOOL_NAME
            },
            "tool completed",
        )
        .await;
    // 输出块：独立 fenced text part。
    frames
        .wait_for(
            |f| {
                frame_type(f) == "message.part.updated"
                    && part_of(f)["type"] == "text"
                    && part_text(&part_of(f)).starts_with("```")
            },
            "tool 输出块",
        )
        .await;
    // 终文本。
    frames
        .wait_for(
            |f| {
                frame_type(f) == "message.part.updated"
                    && part_of(f)["type"] == "text"
                    && part_text(&part_of(f)).contains(FINAL_TEXT)
            },
            "最终文本",
        )
        .await;
    // 收口契约。
    frames
        .wait_for(
            |f| {
                frame_type(f) == "message.updated"
                    && f["frame"]["payload"]["properties"]["info"]["role"] == "assistant"
                    && f["frame"]["payload"]["properties"]["info"]["time"]["completed"].is_number()
            },
            "assistant time.completed",
        )
        .await;
    frames
        .wait_for(
            |f| {
                frame_type(f) == "session.idle"
                    && f["frame"]["payload"]["properties"]["sessionID"] == sid
            },
            "session.idle",
        )
        .await;
    assert_eq!(core.running_len(), 0);
}

/// 编排确实调了 `ensure(sid)` 与 `set_session(sid)`，且带的是本轮 sid
/// （Task 8 裁决的接线点），并且 `run` 确实被驱动过一次。
///
/// 用 [`RecordingRuntime`] 而不是 [`FakeRuntime`]：假件若什么都不记，这条
/// 断言就无从区分「编排没调」与「调了但假件没记」。
///
/// **`set_session` 与 `run` 的先后不在这条断言里**：`#[async_trait]` 把方法体
/// 包进 future，记录发生在编排 poll 它的时候，所以把 `rt.set_session(sid)`
/// 挪到 `rt.run(..)` 之后这条测试仍然绿（实测过）。顺序由 `run_turn_inner`
/// 第 3 → 4 步的行文保证，并由 `tests/e2e_m3.rs::approval_flow_once_and_always`
/// 在真 runtime 上兜住（绑晚了 `permission.asked` 的 `sessionID` 会空）。
#[tokio::test]
async fn orchestration_wires_ensure_set_session_and_run() {
    let (_dir, core, mut frames) = tmp("setsess", cfg_with_mcp(empty_mcp()), empty_mcp());
    let sid = "ses_order";
    open_session(&core, sid);

    let rt = Arc::new(RecordingRuntime::new());
    run_turn(rt.clone(), core.clone(), sid.to_string(), "hi".into()).await;

    assert_eq!(
        rt.ensured().as_deref(),
        Some(sid),
        "ensure 必须收到本轮 sid"
    );
    assert_eq!(
        rt.session().as_deref(),
        Some(sid),
        "set_session 必须收到本轮 sid"
    );
    assert_eq!(
        rt.runs(),
        Some(1),
        "run 必须被驱动一次（编排第 5 步消费事件流）"
    );
    frames
        .wait_for(
            |f| {
                frame_type(f) == "session.idle"
                    && f["frame"]["payload"]["properties"]["sessionID"] == sid
            },
            "session.idle",
        )
        .await;
}

/// `rt.run` 返回 `Err` → 启动失败路径（❌ part），与装配失败同形。
/// 这条覆盖 `runner.run` 自身失败（adk 会话缺失等）的分支。
#[tokio::test]
async fn run_error_takes_startup_failed_path() {
    let (_dir, core, mut frames) = tmp("runerr", cfg_with_mcp(empty_mcp()), empty_mcp());
    let sid = "ses_runerr";
    open_session(&core, sid);

    let rt = RunFailingRuntime::new("runner 拒绝拉起");
    run_turn(Arc::new(rt), core.clone(), sid.to_string(), "hi".into()).await;

    let bad = frames
        .wait_for(
            |f| {
                frame_type(f) == "message.part.updated"
                    && part_of(f)["text"]
                        .as_str()
                        .is_some_and(|t| t.starts_with('❌'))
                    && part_of(f)["error"] == true
            },
            "❌ part",
        )
        .await;
    let text = part_text(&part_of(&bad));
    // adk `AdkError` 的 `Display` 是 `{component}.{category}: {message}`，
    // 所以 ❌ 后面跟的是完整错误串（全角冒号是编排加的）。
    assert_eq!(
        text, "❌ agent 启动失败：model.internal: runner 拒绝拉起",
        "错误文本逐字节（全角冒号 + adk Display 形状）"
    );
    frames
        .wait_for(
            |f| {
                frame_type(f) == "session.idle"
                    && f["frame"]["payload"]["properties"]["sessionID"] == sid
            },
            "session.idle",
        )
        .await;
    assert_eq!(core.running_len(), 0);
}
