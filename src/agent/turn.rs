//! 回合编排（Backend Modularization Task 3）：`TurnRuntime` 接缝 + `run_turn`
//! 主体（从 `agent/events.rs` 逐段搬迁，逻辑与顺序不变）。
//!
//! **为什么要有 `TurnRuntime`**：`run_turn` 原先直接 await adk `Runner`、直接
//! `core.publish`、直接锁 `core.running` —— 三个依赖都是具体类型，编排因此只能
//! 靠 spawn 子进程跑 e2e 才能测到。接缝只覆盖编排真正要替换的那三件事：拿到一个
//! 能跑一轮的东西（`ensure`）、把用户文本变成一个事件流（`run`）、把本轮 sid
//! 交给实现（`set_session`）。
//!
//! **这不是设计文档否决的 Approach C**。被否决的是「为假想的未来框架抽象 agent
//! runtime」——没有第二个实现去验证抽象形状。这里的两个实现是
//! [`AgentRuntimeSeam`]（生产）与 [`crate::agent::testing::FakeRuntime`]（测试），
//! 后者是这个抽象的第一个真实消费者，形状由它验证；接口刻意不扩成完整的
//! `AgentRuntime` 抽象 —— `AgentRuntime` 自己**没有** `impl TurnRuntime`：它的
//! `ensure` 只能是 no-op（装配是 `ensure_runtime` 的事），谁把生产路径接到它身上
//! 就会静默跳过装配，而它的 `run` 要在 REST body 来的会话 id 上 `panic!`。
//!
//! **`run` 是 `async fn`（brief 接口表写的是同步签名，见下方「与 brief 的偏差」）**。
//!
//! **`ensure_runtime` / `ensure_adk_session` 仍留在 `events.rs`**：它们要的是
//! `AgentRuntime` 的具体类型（`runner.session_service()`、`model_key` 字段、
//! `toolsets` 所有权），不是接缝的能力。为此再抽一层 `AgentFactory` trait 只会
//! 多一个没有第二个实现的抽象 —— 正是被否决的那一种。编排的可测性来自接缝，
//! 不来自装配。
//!
//! ## 与 brief 接口表的四处偏差（都是被迫的，理由在此）
//!
//! brief 的接口表写 `fn run(&self, text: &str) -> TurnStream`（同步），Step 3 又写
//! 「`UserId`/`SessionId` 的构造失败在 `run_turn` 里处理」。这两条**不能同时成立**：
//!
//! 1. `Runner::run` 是 `async fn`，同步的 `run` 拿不到 `EventStream`，除非把
//!    future 装箱返回 —— 那等于把 `async` 换成更难读的形状。
//! 2. 更关键的是取消语义。改前 `run_turn_inner` 把 `runner.run(...)` 的 future 和
//!    取消令牌放进**同一个** `tokio::select!`，所以「模型首次往返期间被中止」会
//!    立刻收口（`tests/e2e_m3.rs:712` `abort_during_slow_turn_marks_aborted` 钉的就是
//!    这个行为，占位 🤔 已发、800 ms 慢响应期间 abort）。同步 `run` 做不到这件事：
//!    future 一旦交出，`select!` 就再也拿不到它。
//!
//! 所以 `run` 是 `async fn`（`#[async_trait]`，本仓既有做法见 `safety/policy.rs:11`、
//! `safety/hitl.rs:27`），并且**身份构造留在 `run_turn`**、sid 经 `set_session` 交给
//! 实现 —— 这样 brief Step 3 的「构造失败走 `startup_failed`」原样保留，`run` 内部
//! 不再有会失败的转换。
//!
//! 3. **接缝多一个 `ensure` 方法**（brief 的接口表只有 `run` + `set_session`）。
//!    brief 的形状是「调用方把 runtime 塞进来」，但 `ensure_runtime` 是**懒装配**
//!    且按 sid 缓存具体 `AgentRuntime`（shutdown 要对它 `close_all` 收 MCP 子进程），
//!    调用方在 spawn 回合时手里根本没有 runtime 实例 —— 塞不进去。于是接缝自己
//!    「拿到能跑一轮的东西」：`ensure` 转发 `ensure_runtime` + adk 会话
//!    get-or-create + 把 sid 绑到那个 runtime 的 HITL handler 上，`run` 从缓存取
//!    具体 runtime。
//!
//!    副作用是「装配失败」与「会话建立失败」两条分支变成假件可触达的（否则只能
//!    靠 e2e），这正是要买的可测性。
//!
//! 4. **`ensure` 里多了一步「绑 sid 到 HITL handler」**，编排第 4 步的
//!    `set_session` 因此对生产实现只是「记下 sid」。原因见
//!    [`AgentRuntimeSeam::ensure`]：`ensure_runtime` 缓存命中时返回的是**上一轮**
//!    的 runtime，而 `HitlHandler` 是 `assemble` 时按 runtime 新建的，所以晚绑
//!    会让第二轮起的 `permission.asked` 丢掉 `sessionID`。

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::adk::Content;
use crate::adk::futures::StreamExt;
use crate::agent::events::{
    DiffState, consume_event, ensure_adk_session, ensure_runtime, placeholder_become,
};
use crate::agent::{PLACEHOLDER_READY, PLACEHOLDER_START};
use crate::direct::rest::{Core, Events, RuntimeCache, SessionStore};
use crate::direct::shape;
use crate::direct::translate::{PartStream, Publish, ToolPairing};

use crate::adk::async_trait;

/// 一轮模型输出流。就是 adk 的 `EventStream`（adk-core 3.0 `agent.rs:9`：
/// `Pin<Box<dyn Stream<Item = Result<Event>> + Send>>`）—— 别名只为让接缝的
/// 签名读起来是「回合流」，不引入新的包装类型。
pub type TurnStream = crate::adk::EventStream;

/// 编排需要的三件事，仅此三件（brief 的接口表列了 `run` + `set_session`；`ensure`
/// 是落地时加的第三件，理由见模块头「与 brief 接口表的四处偏差」第 3、4 条）。
#[async_trait]
pub trait TurnRuntime: Send + Sync {
    /// 「拿到一个能跑一轮的东西」：runtime 装配（MCP 连接 + agent 组装，按 sid
    /// 缓存）**加** adk 会话的 get-or-create**加**把本轮 sid 绑到那个 runtime 的
    /// HITL handler 上。`Err` 走 `run_turn` 的启动失败路径 —— 这三件事都是回合的
    /// 第一类失败，不是 panic。
    ///
    /// 放在接缝里而不是 `run_turn` 里，是因为「拿到一个能跑一轮的东西」正是假件
    /// 要替换的那件事：假件没有 MCP、没有模型、没有 toolset、也没有 adk 会话
    /// 服务，但它必须能「装配成功」，否则编排的装配失败与会话建立失败两条分支
    /// 永远只能靠 e2e 触达。三件事合成一个方法是因为它们在生产路径上共享同一次
    /// `ensure_runtime` 结果（会话服务与 HITL handler 都挂在那个 runtime 上），
    /// 拆开会让接缝多出一个只有真实现能回答的问题。
    async fn ensure(&self, sid: &str) -> Result<(), String>;
    /// 拉起一轮，返回事件流。`Err` 走 `run_turn` 的启动失败路径。
    ///
    /// `async`：真实现里 `Runner::run` 的 await 点必须能被 `run_turn` 的取消
    /// `select!` 捕获（见模块头「与 brief 的偏差」）。
    ///
    /// `sid` 是 `run_turn` 已校验过的会话 id（校验失败走 `startup_failed`，不进
    /// 接缝）。
    async fn run(&self, sid: &str, text: &str) -> crate::adk::Result<TurnStream>;
    /// 把本轮 sid 交给实现。
    ///
    /// 真实现（[`AgentRuntimeSeam`]）在这里只是**记下** sid —— `run` 拿它去
    /// `Core.agents` 缓存里取本轮那个 runtime。把 sid 绑到 HITL handler 上发生在
    /// `ensure` 里，因为只有那里拿得到 runtime 实例（详见
    /// [`AgentRuntimeSeam::ensure`] 的注释）。
    fn set_session(&self, sid: &str);
}

/// 回合的固定 user 身份（与 `ensure_adk_session` 建会话时用的同一个）。
pub const TURN_USER_ID: &str = "user";

/// The session's model selection (`{providerID, modelID}`), if any.
fn session_model(core: &Core, sid: &str) -> Option<Value> {
    core.session_model(sid)
}

/// Advance `session.time.updated` and publish `session.updated` (the TUI
/// treats a stale session timestamp as "QUEUED" residue).
fn touch_session(core: &Core, sid: &str) {
    let Some(info) = core.session_update(sid, |sess| {
        sess["time"]["updated"] = json!(shape::now_ms());
    }) else {
        return;
    };
    core.publish("session.updated", json!({ "sessionID": sid, "info": info }));
}

/// Replace the stored copy of the assistant message (matched by id) with the
/// finished `asst`. Rust clones break the Python list-element aliasing, so
/// `time.completed`/`error` must be written back or `GET /message` hydrates
/// a message stuck in the unfinished render state.
fn writeback_message(core: &Core, sid: &str, asst: &Value) {
    let id = asst.get("id").and_then(Value::as_str).unwrap_or("");
    core.message_replace_last(sid, id, asst);
}

/// The shared finish contract (normal / error / cancelled / startup-failure):
/// close the stream, stamp `time.completed`, publish, touch the session,
/// then idle. Missing any step leaves the TUI message unfinished.
async fn finish_contract(core: &Arc<Core>, sid: &str, asst: &mut Value, stream: &mut PartStream) {
    stream.close();
    asst["time"]["completed"] = json!(shape::now_ms());
    writeback_message(core, sid, asst);
    core.publish("message.updated", json!({ "info": asst.clone() }));
    touch_session(core, sid);
    core.publish(
        "session.status",
        json!({ "sessionID": sid, "status": { "type": "idle" } }),
    );
    core.publish("session.idle", json!({ "sessionID": sid }));
}

/// User abort: keep the generated parts, mark the message aborted and idle
/// (opencode aborted-message shape: `error.state = "aborted"`).
async fn finish_cancelled(core: &Arc<Core>, sid: &str, asst: &mut Value, stream: &mut PartStream) {
    let mut p = stream.new_part("text");
    p["text"] = json!("\n⏹ 已取消（用户中止执行）\n");
    stream.add(p);
    stream.close();
    asst["time"]["completed"] = json!(shape::now_ms());
    asst["error"] = json!({
        "type": "error",
        "isRetryable": false,
        "state": "aborted",
        "message": "用户中止执行",
    });
    writeback_message(core, sid, asst);
    core.publish("message.updated", json!({ "info": asst.clone() }));
    touch_session(core, sid);
    core.publish(
        "session.status",
        json!({ "sessionID": sid, "status": { "type": "idle" } }),
    );
    core.publish("session.idle", json!({ "sessionID": sid }));
}

/// Runtime bring-up failure: the placeholder becomes an error marker, then
/// the regular finish contract runs (the reference locks this shape too).
async fn startup_failed(
    core: &Arc<Core>,
    sid: &str,
    asst: &mut Value,
    stream: &mut PartStream,
    cell: &Arc<Mutex<Vec<Value>>>,
    ph: &Value,
    err: &str,
) {
    eprintln!("[direct] turn {sid}: agent 启动失败: {err}");
    placeholder_become(core, cell, ph, &format!("❌ agent 启动失败：{err}"), true);
    finish_contract(core, sid, asst, stream).await;
}

/// Full turn loop: build the assistant message and placeholder, lazily
/// assemble the agent runtime, then drive one `runner.run` stream, finishing
/// every path (normal / error / cancelled / startup failure) with the shared
/// contract. Cleans up the `running` entry for `sid` on exit.
///
/// **接缝的注入点在 `rt`，不在 runtime 缓存**。`Core.agents` 里存的必须是具体
/// `AgentRuntime`：shutdown 要对它 `close_all()` 收 MCP 子进程，而 `TurnRuntime`
/// 没有这个方法（加了就是为假想需求扩接口）。所以缓存保持具体类型，接缝只覆盖
/// 「拿到能跑一轮的东西 + 跑一轮 + 绑 sid」这三件事 —— 也就是编排里唯一可替换
/// 的那部分。
///
/// 测试传 [`crate::agent::testing::FakeRuntime`]；生产路径走 [`AgentRuntimeSeam`]
/// （它在 `ensure` 时才装配、在 `run` 时从 `Core.agents` 缓存取具体 runtime，
/// 保持懒装配 + 按 sid 缓存 + 模型切换重建）。
pub async fn run_turn(rt: Arc<dyn TurnRuntime>, core: Arc<Core>, sid: String, text: String) {
    let token = core.running_token(&sid);
    run_turn_inner(&rt, &core, &sid, &text, token).await;
    core.running_remove(&sid);
}

/// 生产路径的 `TurnRuntime`：把「装配」与「跑一轮」放在同一条接缝后面。
///
/// `ensure` 装配（`ensure_runtime`：懒 + 按 sid 缓存 + 模型切换重建 + 失败不
/// 缓存）、建 adk 会话、把 sid 绑到那个 runtime 的 HITL handler 上，并**把拿到的
/// `Arc` 存下来**；`run` 直接用存下的那个，所以「装配的是谁、跑的就是谁」由构造
/// 保证，而不是靠再查一次缓存碰巧查到同一个。
pub struct AgentRuntimeSeam {
    core: Arc<Core>,
    /// `ensure` 存下的本轮 runtime。`run` 用它，不再回缓存查第二次 —— 查第二次
    /// 会开出「装配与跑用的是两个 runtime」的窗口（会话模型在两步之间变化时
    /// `ensure_runtime` 会重建）。
    runtime: std::sync::Mutex<Option<Arc<crate::agent::AgentRuntime>>>,
}

impl AgentRuntimeSeam {
    pub fn new(core: Arc<Core>) -> Self {
        Self {
            core,
            runtime: std::sync::Mutex::new(None),
        }
    }
}

#[async_trait]
impl TurnRuntime for AgentRuntimeSeam {
    /// 装配 + adk 会话 get-or-create + **把本轮 sid 绑到那个 runtime 的 HITL
    /// handler 上**，并把 `Arc` 存进 [`Self::runtime`] 给 `run` 用。
    ///
    /// 绑 sid 必须在这里做，不能留给编排第 4 步的 `rt.set_session(sid)`：
    /// `AgentRuntimeSeam` 手里没有 runtime 实例（实例在 `Core.agents` 缓存里，
    /// 只有 `ensure_runtime` 拿得到），而 `ensure_runtime` 的 `AgentSlot::Hit`
    /// 分支会**原样返回缓存里的 runtime** —— `HitlHandler` 是 `assemble` 时按
    /// runtime 新建的，所以缓存命中时复用上一轮那个 handler。改前不存在这个
    /// 问题：`ensure_runtime` 的返回值就是本轮 runtime，`runtime.set_session(sid)`
    /// 直接打在它身上。若把绑定推迟到编排第 4 步，seam 只能打在自己身上、到不了
    /// 任何 handler，表现是第二轮起的 `permission.asked` 的 `sessionID` 变成空串
    /// （`tests/e2e_m3.rs` 场景 2 `approval_flow_once_and_always` 钉的就是这个
    /// 字段，实测红）。在 `ensure` 里绑，每轮拿到的都是本轮实际要用的那个
    /// runtime，与改前逐字等价。
    async fn ensure(&self, sid: &str) -> Result<(), String> {
        let rt = ensure_runtime(&self.core, sid).await?;
        ensure_adk_session(&rt, sid).await?;
        rt.set_session(sid);
        *self.runtime.lock().unwrap() = Some(rt);
        Ok(())
    }

    async fn run(&self, sid: &str, text: &str) -> crate::adk::Result<TurnStream> {
        // `ensure` 一定在 `run` 之前被编排调用（`run_turn_inner` 第 3 步 → 第 5
        // 步），所以这里的 `expect` 针对的是接缝自己的调用契约，不是用户输入。
        let rt = self
            .runtime
            .lock()
            .unwrap()
            .clone()
            .expect("run_turn 保证 ensure 先于 run");
        rt.runner
            .run(
                crate::adk::UserId::try_from(TURN_USER_ID).map_err(|e| self_err(&e))?,
                crate::adk::SessionId::try_from(sid).map_err(|e| self_err(&e))?,
                Content::new("user").with_text(text),
            )
            .await
    }

    /// 记下本轮 sid 没有意义（`run` 直接用 `ensure` 存下的 runtime），所以这里是
    /// no-op —— 保留方法只为让接缝的调用方（编排第 4 步）不必区分实现。
    fn set_session(&self, _sid: &str) {}
}

fn self_err(e: &crate::adk::IdentityError) -> crate::adk::AdkError {
    crate::adk::AdkError::internal(
        crate::adk::ErrorComponent::Agent,
        "identity.invalid",
        e.to_string(),
    )
}

async fn run_turn_inner(
    rt: &Arc<dyn TurnRuntime>,
    core: &Arc<Core>,
    sid: &str,
    text: &str,
    token: Option<CancellationToken>,
) {
    // 1. assistant message: the model tag follows the session's selection so
    //    the TUI's message-level model label matches what was actually used.
    let mut asst_raw = json!({
        "id": shape::new_id("msg"),
        "sessionID": sid,
        "role": "assistant",
        "time": { "created": shape::now_ms() },
    });
    if let Some(m) = session_model(core, sid) {
        asst_raw["providerID"] = m
            .get("providerID")
            .cloned()
            .unwrap_or_else(|| json!(shape::PROVIDER_ID));
        asst_raw["modelID"] = m
            .get("modelID")
            .cloned()
            .unwrap_or_else(|| json!(shape::MODEL_ID));
    }
    let mut asst = shape::v1_message_info(&asst_raw);
    let msg_id = asst
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    core.message_append(sid, asst.clone());
    core.publish("message.updated", json!({ "info": asst.clone() }));
    core.publish(
        "session.status",
        json!({ "sessionID": sid, "status": { "type": "working" } }),
    );

    // 2. placeholder: appended to the part table directly, then registered
    //    with the stream so first real content retires it.
    let cell: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    core.part_insert(&msg_id, cell.clone());
    let publish = {
        let core = core.clone();
        Arc::new(move |t: &str, d: Value| core.publish(t, d)) as Publish
    };
    let mut stream = PartStream::new(msg_id.clone(), sid.to_string(), cell.clone(), publish);
    let mut ph = stream.new_part("text");
    ph["text"] = json!(PLACEHOLDER_START);
    cell.lock().unwrap().push(ph.clone());
    core.publish("message.part.updated", json!({ "part": ph.clone() }));
    stream.set_placeholder(ph.clone());

    // 3. runtime bring-up (MCP connect + agent assembly), cached per sid.
    //    走接缝：假件在这里「装配成功」而不碰 MCP / 模型。
    if let Err(err) = rt.ensure(sid).await {
        startup_failed(core, sid, &mut asst, &mut stream, &cell, &ph, &err).await;
        return;
    }
    placeholder_become(core, &cell, &ph, PLACEHOLDER_READY, false);

    // If the turn was aborted while the runtime was starting, finish as
    // cancelled without touching the model.
    if token.as_ref().is_some_and(|t| t.is_cancelled()) {
        finish_cancelled(core, sid, &mut asst, &mut stream).await;
        return;
    }

    // 4. HITL approvals for this turn carry the session id (Task 8 ruling).
    //    改前这里是 `runtime.set_session(sid)`（`ensure_runtime` 的返回值）；现在
    //    编排手里只有接缝，真正的绑定在 `AgentRuntimeSeam::ensure` 里（第 3 步）
    //    —— 那是唯一拿得到本轮 runtime 实例的地方，也是唯一能保持「绑的就是本轮
    //    要跑的那个」的位置。这一步对生产实现是 no-op，保留只为让编排不必区分实现。
    rt.set_session(sid);
    // 会话 id 校验留在这里：失败要走 `startup_failed`（❌ part + 收口契约），而
    // 那条路径要 `cell` / `ph` / `stream` 都在手边 —— 塞进接缝就得让接缝的失败以
    // 另一种错误类型出现，把编排的错误处理劈成两半。
    //
    // `UserId::try_from(TURN_USER_ID)` 的校验**不**在这里：它是固定常量
    // `"user"`，转换不可能失败，写一条永远到不了的 `startup_failed` 分支只会让
    // 下一个读者以为这条分支被覆盖过（审查 finding 2）。user 身份的转换在
    // `AgentRuntimeSeam::run` 里做，失败作为 `Err` 回到编排的 `run` 错误分支。
    if let Err(e) = crate::adk::SessionId::try_from(sid) {
        startup_failed(
            core,
            sid,
            &mut asst,
            &mut stream,
            &cell,
            &ph,
            &e.to_string(),
        )
        .await;
        return;
    }
    // `run()` itself may take a while (first model round trip); wrap it in
    // the same select as the stream loop so an abort during the model wait
    // finishes immediately instead of waiting for the first event.
    let run_fut = rt.run(sid, text);
    let es = match &token {
        Some(tok) => {
            tokio::select! {
                _ = tok.cancelled() => {
                    finish_cancelled(core, sid, &mut asst, &mut stream).await;
                    return;
                }
                res = run_fut => res,
            }
        }
        None => run_fut.await,
    };
    let mut es = match es {
        Ok(s) => s,
        Err(err) => {
            startup_failed(
                core,
                sid,
                &mut asst,
                &mut stream,
                &cell,
                &ph,
                &err.to_string(),
            )
            .await;
            return;
        }
    };

    // 5. consume the event stream; cooperative cancellation via the token.
    let mut seen = DiffState::default();
    let mut pairing = ToolPairing::new();
    loop {
        let item = match &token {
            Some(tok) => {
                tokio::select! {
                    _ = tok.cancelled() => {
                        finish_cancelled(core, sid, &mut asst, &mut stream).await;
                        return;
                    }
                    item = es.next() => item,
                }
            }
            None => es.next().await,
        };
        match item {
            None => break,
            Some(Err(err)) => {
                eprintln!("[direct] turn {sid} error: {err:?}");
                let mut p = stream.new_part("text");
                p["text"] = json!(format!("\n[agent 错误] {err}"));
                p["error"] = json!(true);
                stream.add(p);
                finish_contract(core, sid, &mut asst, &mut stream).await;
                return;
            }
            Some(Ok(event)) => consume_event(&mut stream, &mut pairing, &mut seen, &event),
        }
    }

    // 6. normal finish (the reference's last event is the terminal snapshot,
    //    whose diff yields nothing new — the stream simply ends).
    finish_contract(core, sid, &mut asst, &mut stream).await;
}
#[cfg(test)]
mod tests {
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
                        && f["frame"]["payload"]["properties"]["info"]["time"]["completed"]
                            .is_number()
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
                        && f["frame"]["payload"]["properties"]["info"]["error"]["state"]
                            == "aborted"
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
                        && f["frame"]["payload"]["properties"]["info"]["time"]["completed"]
                            .is_number()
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
}
