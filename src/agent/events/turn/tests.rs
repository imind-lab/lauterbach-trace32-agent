//! 回合编排的测试（Backend Modularization Task 4：从 `agent/turn.rs` 的
//! `mod tests` 搬出，断言逐字不变；Task 5 把夹具抽到 `fixtures.rs`）。
//!
//! 这六个分支此前只能靠 spawn 子进程跑 e2e 触达；`TurnRuntime` 接缝把它们变成
//! 单进程可断言的：装配失败 / 流中途错误 / 装配期取消 / id 转换失败 /
//! 正常回合的完整 part 序列 / 编排接线（ensure → set_session → run）。

use super::fixtures::*;
use super::*;
use crate::agent::testing::{FakeRuntime, RecordingRuntime, RunFailingRuntime, e2e_shape::*};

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

// ---------------------------------------------------------- 冻结文本

/// **回归保护（Task 5 Step 1）**：装配失败路径的 part 文本逐字节冻结。
///
/// 现有断言（[`runtime_assembly_failure_marks_placeholder_and_finishes`]）只钉
/// `starts_with("❌ agent 启动失败：")` + 两个 `contains`，而
/// `tests/e2e_m3.rs:775` 更宽（只 `contains("[agent 错误]")`）。三者都抓不到
/// 「全角 `：` 被改成半角 `:`」或「中间多/少一个空格」这类漂移 —— 而这正是
/// Task 5 把 `Result<_, String>` 换成 `thiserror` 枚举时最容易碰到的东西：
/// 枚举的 `#[error("...")]` 模板与旧的 `format!` 模板是两处字面量。
///
/// 所以这里断言**完整字符串**：`❌ agent 启动失败：` + `ensure_runtime` 对
/// `connect_servers` 错误的包装（`MCP 配置加载失败：` / 裸 `Err`）+
/// `registry` 的 server 名与原因。失败原因里的 OS 文本（`No such file or
/// directory`）随平台而变，所以只钉到「冒号 + 空格」为止，后面用
/// `starts_with` 收尾。
#[tokio::test]
async fn error_text_startup_failure_is_byte_frozen() {
    let (_dir, core, mut frames) = tmp("frozen-asm", cfg_with_mcp(broken_mcp()), broken_mcp());
    let sid = "ses_frozen_asm";
    open_session(&core, sid);

    let rt = AgentRuntimeSeam::new(core.clone());
    run_turn(Arc::new(rt), core.clone(), sid.to_string(), "hi".into()).await;

    let bad = frames
        .wait_for(
            |f| {
                frame_type(f) == "message.part.updated"
                    && part_of(f)["error"] == true
                    && part_of(f)["text"]
                        .as_str()
                        .is_some_and(|t| t.starts_with('❌'))
            },
            "❌ part",
        )
        .await;
    let text = part_text(&part_of(&bad));

    // 逐字面前缀：`❌ agent 启动失败：`（全角冒号 U+FF1A，前后无多余空格）。
    const PREFIX: &str = "❌ agent 启动失败：";
    assert!(
        text.starts_with(PREFIX),
        "前缀逐字节（含全角冒号）：{text:?}"
    );
    let rest = &text[PREFIX.len()..];
    // 后半段是 `ensure_runtime` 的错误串：`connect_servers` 的
    // `server <名>: 拉起子进程失败: <OS 文本>` 原样透传（没有额外包装）。
    let tail = rest
        .strip_prefix("server bad: 拉起子进程失败: ")
        .unwrap_or_else(|| panic!("registry 错误串逐字节（`server <名>: 原因: `）：{rest:?}"));
    // OS 文本随平台而变（macOS/Linux/Windows 各不同），只钉「非空、无残留冒号」。
    assert!(!tail.is_empty(), "OS 原因不可为空：{text:?}");
    assert!(!text.contains("agent 启动失败:"), "半角冒号漂移：{text:?}");
}

/// **回归保护（Task 5 Step 1）**：模型流错误路径的 part 文本逐字节冻结
/// （前导换行 + `\n[agent 错误] ` + adk `AdkError` 的 `Display`）。
///
/// 同上一条：`tests/e2e_m3.rs` 只 `contains("[agent 错误]")`，抓不到前导 `\n`
/// 或 `[agent 错误]` 后那个空格的漂移。adk 的 `Display` 是
/// `{component}.{category}: {message}`（`adk-core-3.0.0/src/error.rs:296`），
/// 这里连那半截一起钉住。
#[tokio::test]
async fn error_text_stream_error_is_byte_frozen() {
    let (_dir, core, mut frames) = tmp("frozen-err", cfg_with_mcp(empty_mcp()), empty_mcp());
    let sid = "ses_frozen_err";
    open_session(&core, sid);

    let rt = FakeRuntime::new()
        .with_events(vec![
            FakeRuntime::text_event("前文"),
            FakeRuntime::text_event("不会到达"),
        ])
        .with_error_at(1);
    run_turn(Arc::new(rt), core.clone(), sid.to_string(), "hi".into()).await;

    let bad = frames
        .wait_for(
            |f| {
                frame_type(f) == "message.part.updated"
                    && part_text(&part_of(f)).contains("[agent 错误]")
            },
            "[agent 错误] part",
        )
        .await;
    let text = part_text(&part_of(&bad));
    assert_eq!(
        text, "前文\n[agent 错误] model.internal: 模型流中途错误",
        "前导换行 + 前缀 + adk Display 逐字节"
    );
}

// ---------------------------------------------------------- 分支 ④

/// 模型流中途错误 → `\n[agent 错误] {err}` part（`error: true`）+ 收口契约。
/// 这是 `tests/e2e_m3.rs` 场景 5（provider HTTP 500）的进程内版本。
///
/// **纠正（2026-12-29 评审波 group 2 / F11）**：这条测试原先断言
/// `part_of(&bad).get("error").is_none()`，注释称之为「改前既有行为」。那是
/// 把 bug 钉成了规格：`PartStream::add` 的相邻合并分支只写 `last["text"]`，
/// `turn.rs` 设在错误 part 上的 `error: true` 在错误文本与前文合并进同一
/// part 时被丢掉 —— 模型流中途 500 于是渲染成普通助手文本（无重试按钮、
/// 无错误着色），`finish_contract` 也不带任何错误态。合并路径现已传播
/// `error` 标记（`translate/part_stream.rs`），本测试随之改为断言
/// `error == true`。`tests/e2e_m3.rs` 场景 5 一直断言 `error == true`（那条
/// 回合错误是第一个 part、没有可合并前驱，所以改前也过）—— 两条现在一致。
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

    // 错误文本与前文合并进同一个 part（相邻 text 合并语义），而 `error: true`
    // 必须随合并存活（F11 修复点）。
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
    assert_eq!(
        part_of(&bad).get("error"),
        Some(&json!(true)),
        "合并进前文的错误 part 必须保留 error 标记（F11：改前合并分支只写 text，标记被丢）"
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
