//! 回合编排的内存假件（Backend Modularization Task 3）。
//!
//! **为什么需要第二个 `TurnRuntime` 实现**：`run_turn` 原先直接 await adk
//! `Runner`、直接 `core.publish`、直接锁 `core.running` —— 三个依赖都是具体
//! 类型，没有一个是可替换的，于是「回合怎么走完」只能靠 spawn 子进程跑 e2e
//! 才能测到。抽出一个只有三个方法的接缝（`ensure` / `run` / `set_session`）之后，
//! 编排里那五个此前只能靠 e2e 触达的分支（装配失败 / 会话建立失败 / id 转换失败 /
//! 流中途错误 / 装配期取消）可以在一个进程里被断言。
//!
//! **这不是设计文档否决的 Approach C**：被否决的是「为假想的未来框架抽象 agent
//! runtime」——没有第二个实现去验证抽象形状。这里假件就是第二个实现，也是这个
//! 抽象的第一个真实消费者，形状由它验证。接口只覆盖 `run_turn` 真正用到的三件
//! 事：装配、跑一轮、绑 sid。
//!
//! **假件发的是真 adk `Event`**，不是简化表示：`Event::new("inv")` +
//! `llm_response = LlmResponse::new(Content::new("model").with_text(..))`。
//! 这样 `part_to_v1` 的转换逻辑仍然是被真实 adk 类型测的，而不是被假件的私有
//! 数据结构测的。

use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::adk::{Content, Event, EventStream, LlmResponse, Part};
use crate::agent::events::{TurnRuntime, TurnStream};

use crate::adk::async_trait;

/// 取自 `tests/e2e_m3.rs:390` `prompt_drives_tool_card_to_completion`，
/// 真 runtime 下必须同形。
///
/// `tests/` 是独立的集成测试 crate，`src/` 引不到它的常量，所以这里是字面量
/// 转录。这条重复是**故意的**（Review Focus 第 5 条）：真 runtime 的形状若变
/// 而假件未变，e2e 与单测会一个红一个绿，分叉立刻可见。
pub mod e2e_shape {
    /// 最终文本 part（`tests/e2e_m3.rs:470` 的 `contains("目标已停止")`）。
    pub const FINAL_TEXT: &str = "目标已停止，状态读取正常。";
    /// 工具卡片 part 的 `tool` 字段（`tests/e2e_m3.rs:441`；图标与工具名之间
    /// 恰好一个空格）。
    pub const TOOL_LABEL: &str = " get_state";
    /// 工具运行中状态的 `status`（`tests/e2e_m3.rs:443`）。
    pub const STATUS_RUNNING: &str = "running";
    /// 工具完成后状态的 `status`（`tests/e2e_m3.rs:452`）。
    pub const STATUS_COMPLETED: &str = "completed";
    /// 完成后工具状态的 `title`。
    pub const TOOL_NAME: &str = "get_state";
    /// 完成后工具状态的 `output`（假件给 `2`，e2e 的 stub broker 给
    /// `{"state":0}` 的 JSON —— 这里钉的是**形状**，不是某次调用的值）。
    pub const OUTPUT: &str = "2";
}

/// 发固定事件序列（可在指定下标注入错误）的 `TurnRuntime` 假件。
pub struct FakeRuntime {
    events: Vec<Event>,
    error_at: Option<usize>,
    /// `set_session` 收到的 sid（Task 8 的「审批带会话 id」裁决靠这条路径）。
    session: Mutex<Option<String>>,
    /// `ensure` 收到的 sid —— 编排在 `set_session` **之前**调 `ensure`，是两个
    /// 独立的接线点，各自都要能被断言。
    ensured: Mutex<Option<String>>,
}

impl Default for FakeRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeRuntime {
    pub fn new() -> Self {
        Self {
            events: Vec::new(),
            error_at: None,
            session: Mutex::new(None),
            ensured: Mutex::new(None),
        }
    }

    /// 一个终帧文本事件（`partial: false` → 走 `diff_parts` 的快照分支）。
    pub fn text_event(text: &str) -> Event {
        let mut ev = Event::new("inv");
        ev.llm_response = LlmResponse::new(Content::new("model").with_text(text));
        ev
    }

    /// 一个终帧 function_call 事件。
    pub fn call_event(id: &str, name: &str, args: Value) -> Event {
        let mut ev = Event::new("inv");
        ev.llm_response = LlmResponse::new(Content {
            role: "model".to_string(),
            parts: vec![Part::FunctionCall {
                name: name.to_string(),
                args,
                id: Some(id.to_string()),
                thought_signature: None,
            }],
        });
        ev
    }

    /// 一个终帧 function_response 事件。
    pub fn response_event(id: &str, name: &str, output: Value) -> Event {
        let mut ev = Event::new("inv");
        ev.llm_response = LlmResponse::new(Content {
            role: "model".to_string(),
            parts: vec![Part::FunctionResponse {
                function_response: crate::adk::FunctionResponseData::new(name, output),
                id: Some(id.to_string()),
                annotations: None,
            }],
        });
        ev
    }

    /// 设置事件序列。
    pub fn with_events(mut self, events: Vec<Event>) -> Self {
        self.events = events;
        self
    }

    /// 在序列下标 `i` 处产出一个错误项（模型流中途失败）。
    pub fn with_error_at(mut self, i: usize) -> Self {
        self.error_at = Some(i);
        self
    }

    /// `set_session` 收到的 sid。
    pub fn session(&self) -> Option<String> {
        self.session.lock().unwrap().clone()
    }

    /// `ensure` 收到的 sid（编排装配阶段的入参）。
    pub fn ensured(&self) -> Option<String> {
        self.ensured.lock().unwrap().clone()
    }
}

#[async_trait]
impl TurnRuntime for FakeRuntime {
    /// 假件没有 MCP、没有模型、没有 toolset、也没有 adk 会话服务，所以「装配」
    /// 对它来说只是记下 sid。要覆盖装配失败分支用 [`FailingRuntime`]。
    async fn ensure(&self, sid: &str) -> Result<(), String> {
        *self.ensured.lock().unwrap() = Some(sid.to_string());
        Ok(())
    }

    async fn run(&self, _sid: &str, _text: &str) -> crate::adk::Result<TurnStream> {
        // `Box::pin(stream::iter(..))` 的内联 async block 会借走 `events` /
        // `error_at`，所以先在栈上 clone 一份再 move 进去。
        let events = self.events.clone();
        let error_at = self.error_at;
        Ok(Box::pin(crate::adk::futures::stream::iter(
            events
                .into_iter()
                .enumerate()
                .map(move |(i, ev)| match error_at {
                    Some(k) if k == i => Err(crate::adk::AdkError::internal(
                        crate::adk::ErrorComponent::Model,
                        "stream.error",
                        "模型流中途错误",
                    )),
                    _ => Ok(ev),
                })
                .collect::<Vec<_>>(),
        )))
    }

    fn set_session(&self, sid: &str) {
        *self.session.lock().unwrap() = Some(sid.to_string());
    }

    fn begin_turn(&self) {}
}

/// 一个「装配就失败」的假件：`ensure` 直接回错，覆盖 `run_turn` 里
/// `rt.ensure(..)` 返回 `Err` 的分支（启动失败 → ❌ part + 收口契约）。
///
/// 这就是编排第 3 步的两类真实失败（runtime 装配失败 / adk 会话建立失败）在假件
/// 里的形态 —— 生产路径上它们分别是 `ensure_runtime` 与 `ensure_adk_session` 的
/// `Err`，接缝把两者收敛成同一个「拿不到能跑一轮的东西」。
pub struct FailingRuntime {
    msg: String,
}

impl FailingRuntime {
    pub fn new(msg: &str) -> Self {
        Self {
            msg: msg.to_string(),
        }
    }
}

#[async_trait]
impl TurnRuntime for FailingRuntime {
    async fn ensure(&self, _sid: &str) -> Result<(), String> {
        Err(self.msg.clone())
    }

    async fn run(&self, _sid: &str, _text: &str) -> crate::adk::Result<TurnStream> {
        unreachable!("ensure 已经失败，编排不该走到 run")
    }

    fn set_session(&self, _sid: &str) {}

    fn begin_turn(&self) {}
}

/// 一个「拉起就失败」的假件：`run` 直接回错，覆盖 `rt.run(..)` 返回 `Err` 的分支
/// （`Runner::run` 自身失败，例如 adk 会话缺失）—— 与装配失败同形（❌ part +
/// 收口契约），但走的是编排里另一处错误处理。
pub struct RunFailingRuntime {
    msg: String,
}

impl RunFailingRuntime {
    pub fn new(msg: &str) -> Self {
        Self {
            msg: msg.to_string(),
        }
    }
}

#[async_trait]
impl TurnRuntime for RunFailingRuntime {
    async fn ensure(&self, _sid: &str) -> Result<(), String> {
        Ok(())
    }

    async fn run(&self, _sid: &str, _text: &str) -> crate::adk::Result<TurnStream> {
        Err(crate::adk::AdkError::internal(
            crate::adk::ErrorComponent::Model,
            "run.failed",
            self.msg.clone(),
        ))
    }

    fn set_session(&self, _sid: &str) {}

    fn begin_turn(&self) {}
}

/// 接线记录器：`ensure` / `set_session` 各自收到什么 sid，以及 `run` 有没有被调到。
///
/// 存在的理由是**让编排的接线断言有区分力**。假件若什么都不记，
/// `turn.rs::tests::orchestration_wires_ensure_and_set_session_with_the_turn_sid`
/// 就无从区分「编排没调」与「调了但假件没记」—— 两者都读成 `None`。
///
/// **它记不到 `set_session` 与 `run` 的先后**：`#[async_trait]` 把方法体包进
/// future，`rt.run(..)` 只是构造 future，真正的记录发生在编排 `poll` 它的时候。
/// 顺序因此不被断言，而是由 `run_turn_inner` 第 3 → 4 步的行文保证（我实测过：
/// 把 `rt.set_session(sid)` 挪到 `rt.run(..)` 之后，这条记录仍是 `true`）。
pub struct RecordingRuntime {
    ensured: Mutex<Option<String>>,
    session: Mutex<Option<String>>,
    /// `run` 被 poll 到的次数。`None` = 从未被 poll 过。
    runs: Mutex<Option<usize>>,
}

impl RecordingRuntime {
    pub fn new() -> Self {
        Self {
            ensured: Mutex::new(None),
            session: Mutex::new(None),
            runs: Mutex::new(None),
        }
    }

    pub fn ensured(&self) -> Option<String> {
        self.ensured.lock().unwrap().clone()
    }

    pub fn session(&self) -> Option<String> {
        self.session.lock().unwrap().clone()
    }

    /// `run` 被 poll 到的次数。`None` = `run` 从未发生。
    pub fn runs(&self) -> Option<usize> {
        *self.runs.lock().unwrap()
    }
}

impl Default for RecordingRuntime {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl TurnRuntime for RecordingRuntime {
    async fn ensure(&self, sid: &str) -> Result<(), String> {
        *self.ensured.lock().unwrap() = Some(sid.to_string());
        Ok(())
    }

    async fn run(&self, _sid: &str, _text: &str) -> crate::adk::Result<TurnStream> {
        // 同一把 `Mutex` 锁不能重入：先取出旧值、guard 随语句结束释放，再写回。
        let prev = *self.runs.lock().unwrap();
        *self.runs.lock().unwrap() = Some(prev.unwrap_or(0) + 1);
        Ok(Box::pin(crate::adk::futures::stream::empty()))
    }

    fn set_session(&self, sid: &str) {
        *self.session.lock().unwrap() = Some(sid.to_string());
    }

    fn begin_turn(&self) {}
}

/// `Arc::new(FakeRuntime) as Arc<dyn TurnRuntime>` 必须能通过类型检查 ——
/// 这是 `run_turn(rt: Arc<dyn TurnRuntime>, ..)` 的签名断言，也是「假件是这个
/// 抽象的第二个实现」的编译期证据。
#[cfg(test)]
mod tests {
    use super::e2e_shape::*;
    use super::*;
    use crate::adk::futures::StreamExt;
    use crate::agent::events::part_to_v1;

    fn keys(v: &Value) -> Vec<&String> {
        v.as_object().unwrap().keys().collect()
    }

    /// 假件发的是真 adk `Event`，且经 `part_to_v1` 后落在 e2e 钉住的形状上
    /// （Review Focus 第 5 条）。
    #[tokio::test]
    async fn fake_emits_real_adk_events_with_e2e_shapes() {
        let rt = FakeRuntime::new()
            .with_events(vec![
                FakeRuntime::call_event("call_get", TOOL_NAME, serde_json::json!({})),
                FakeRuntime::response_event("call_get", TOOL_NAME, serde_json::json!(2)),
                FakeRuntime::text_event(FINAL_TEXT),
            ])
            .with_error_at(usize::MAX);

        let mut stream = rt.run("ses_1", "读一下状态").await.unwrap();
        let events: Vec<Event> = stream
            .by_ref()
            .map(|r| r.unwrap())
            .collect::<Vec<_>>()
            .await;
        assert_eq!(events.len(), 3, "假件必须原样发出三个真 adk 事件");

        // 键集合 + type + 文本，逐项对齐 e2e。
        let call = part_to_v1(&events[0].llm_response.content.as_ref().unwrap().parts[0]);
        assert_eq!(
            keys(&call),
            vec!["type", "id", "name", "args"],
            "call 键集合"
        );
        assert_eq!(call["type"], "function_call");
        assert_eq!(call["id"], "call_get");
        assert_eq!(call["name"], TOOL_NAME);

        let resp = part_to_v1(&events[1].llm_response.content.as_ref().unwrap().parts[0]);
        assert_eq!(
            keys(&resp),
            vec!["type", "id", "name", "output"],
            "response 键集合"
        );
        assert_eq!(resp["type"], "function_response");
        assert_eq!(resp["output"], OUTPUT);

        let text = part_to_v1(&events[2].llm_response.content.as_ref().unwrap().parts[0]);
        assert_eq!(keys(&text), vec!["type", "text"], "text 键集合");
        assert_eq!(text["type"], "text");
        assert_eq!(text["text"], FINAL_TEXT);

        // 终帧：partial=false 走 diff_parts 的快照分支；turn_complete 为真。
        assert!(!events[2].llm_response.partial);
        assert!(events[2].llm_response.turn_complete);
    }

    /// `error_at` 注入：该下标产出 `Err`，其余正常。
    #[tokio::test]
    async fn error_at_index_produces_an_error_item() {
        let rt = FakeRuntime::new()
            .with_events(vec![
                FakeRuntime::text_event("第一段"),
                FakeRuntime::text_event("第二段"),
            ])
            .with_error_at(1);
        let mut stream = rt.run("ses_1", "x").await.unwrap();
        let items: Vec<crate::adk::Result<Event>> = stream.by_ref().collect::<Vec<_>>().await;
        assert_eq!(items.len(), 2);
        assert!(items[0].is_ok());
        let err = items[1].as_ref().unwrap_err();
        assert!(err.to_string().contains("模型流中途错误"));
    }

    #[tokio::test]
    async fn failing_runtime_ensure_is_an_error() {
        let rt = FailingRuntime::new("装配失败");
        assert_eq!(rt.ensure("ses_1").await.err(), Some("装配失败".to_string()));
    }

    #[tokio::test]
    async fn run_failing_runtime_run_is_an_error() {
        let rt = RunFailingRuntime::new("runner 拒绝拉起");
        let err = rt.run("ses_1", "x").await.err().expect("必须失败");
        assert_eq!(err.to_string(), "model.internal: runner 拒绝拉起");
    }

    /// `ensure` 收到编排给的 sid（与 `set_session` 是两个接线点）。
    #[tokio::test]
    async fn ensure_receives_the_turn_sid() {
        let rt = FakeRuntime::new();
        assert_eq!(rt.ensured(), None, "未调用前应为 None");
        rt.ensure("ses_1").await.unwrap();
        assert_eq!(rt.ensured().as_deref(), Some("ses_1"));
    }

    /// 记录器三个接线点都记得到；`runs` 能区分「`run` 没发生」与「发生了 N 次」。
    #[tokio::test]
    async fn recording_runtime_records_every_wiring_point() {
        let rt = RecordingRuntime::new();
        assert_eq!(rt.ensured(), None, "未调用前应为 None");
        assert_eq!(rt.session(), None, "未调用前应为 None");
        assert_eq!(rt.runs(), None, "`run` 未发生时为 None");

        rt.ensure("ses_1").await.unwrap();
        rt.set_session("ses_1");
        // `run` 返回的是流，不 poll 就什么都不会发生（`unused_must_use` 钉着这点）。
        // 这里要的是「被驱动过」，所以消费到空为止。
        let mut st = rt.run("ses_1", "x").await.unwrap();
        while st.next().await.is_some() {}
        let mut st = rt.run("ses_1", "y").await.unwrap();
        while st.next().await.is_some() {}
        assert_eq!(rt.ensured().as_deref(), Some("ses_1"));
        assert_eq!(rt.session().as_deref(), Some("ses_1"));
        assert_eq!(rt.runs(), Some(2), "两次 run 都要记到");
    }

    /// 签名断言：`run_turn` 收 `Arc<dyn TurnRuntime>`，四个假件都要能被塞进去。
    #[test]
    fn fakes_are_turn_runtime_impls() {
        let _: Arc<dyn TurnRuntime> = Arc::new(FakeRuntime::new());
        let _: Arc<dyn TurnRuntime> = Arc::new(FailingRuntime::new("x"));
        let _: Arc<dyn TurnRuntime> = Arc::new(RunFailingRuntime::new("x"));
        let _: Arc<dyn TurnRuntime> = Arc::new(RecordingRuntime::new());
        // `TurnStream` 就是 adk 的 `EventStream`，不是新包装类型。
        let _: fn() -> EventStream = || Box::pin(crate::adk::futures::stream::empty());
    }
}
