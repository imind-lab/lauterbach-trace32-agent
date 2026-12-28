# 后端结构性重构实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把 Rust 后端三个超大文件与裸锁全局状态重构为带元数据的路由表、私有字段的能力视图、可单测的回合编排，全程不改 NDJSON 线协议的任何字节。

**Architecture:** 五个行为保持的阶段，每个阶段一个独立提交并过全部门禁。路由表从 `match` 语句变成携带「红线契约」元数据的静态表；`Core` 的 14 个 `pub` 字段改为私有并按消费者切成 5 个能力视图；`run_turn` 改为依赖 `TurnRuntime` trait（生产实现包 `AgentRuntime`，测试实现是发真 adk 事件的内存假件）；三个大文件按职责拆分且测试随代码走；库层 14 处 `Result<_, String>` 换成分层 thiserror 错误。

**Tech Stack:** Rust edition 2024 / rust-version 1.100；adk-rust 3.0（features `mcp` + `openai`）；tokio 1.54；serde_json（`preserve_order`）；thiserror 2.0.21（现已声明但未使用）。

**Spec:** `docs/superpowers/specs/2026-12-29-backend-modularization-design.md`

## Global Constraints

- Rust **edition 2024**，`rust-version = "1.100"`（MSRV 取 lauterbach-trace32-mcp 的要求）。
- **不改 NDJSON 线协议的任何字节**：帧格式、字段名、字段顺序、`hello`/`event`/`rest`/`rest_reply`/`quit` 语义全部不变。`tests/direct_protocol.rs`（488 行）是契约测试。
- **不动 agent-tui submodule**，不改 `direct.ts`。
- **不引入**：web server 监听端口、Rust `opentui` crate、对 broker 内部模块的直接链接、在协议帧写路径外碰 stdout。
- **stdout 只能写协议帧**；stderr 是审计通道（`[direct] ...` 前缀）。
- 每个提交都要过：`cargo test` 全绿 + `cargo clippy --all-targets -- -D warnings` + `cargo fmt --check`。
- **flaky 测试严格门禁**：`tests/e2e_m3.rs::abort_during_slow_turn_marks_aborted` 红了阻塞提交，先对照干净树排查是回归还是 flake，不掩盖、不跳过、不 `#[ignore]`。
- **测试数量不许减少**：现有 `tests/` 6 文件 2157 行与 `src/` 内联测试中，任何一条都不许删除或放宽断言来让重构通过。搬运测试模块是允许的。
- **用户可见错误文本逐字节冻结**（见 Task 5）。
- 禁止自动 `git push`；只本地 commit。commit 不带 `Co-Authored-By` / 任何 AI 署名。
- 前端若被动到（本计划不应动）：`bun install` + TUI 冒烟。

## Review Focus

这些是 spec 隐含、但没有任何任务测试直接覆盖的失效模式。每条在拥有该代码的任务里补一个测试钉住。

1. **路由表漏一条路由** → 该路径从「有 handler」变成 404，TUI 侧 SDK 拿到无 `data` 的 404 静默短路，界面缺数据但不报错。钉在 Task 1：测试断言路由表条目数与现有 `match` 的分支数相等，且逐条列出。
2. **通配段吞掉具体路由** → `GET /session/status` 被 `GET /session/{sid}` 抢先匹配，返回某个不存在的会话而不是状态。钉在 Task 1：测试断言字面量段优先于通配段。
3. **红线 handler 在缺配置时返回 404** → bootstrap 用 `throwOnError` 调 `/config/providers` 等，非 2xx 直接致命退出，TUI 起不来。钉在 Task 1：测试用空 home 断言四条红线路由仍返回 200 合法形状。
4. **能力视图暴露面过宽** → 视图把不该给的能力也给了（如审批模块拿到整个 `Core` 从而能改会话），痛点 3 名义上解决、实际上边界更松。钉在 Task 2 Step 1：构造签名断言 `HitlHandler::new` 只接受 `(Arc<dyn Approvals>, Arc<dyn Events>)`，不再接受 `Arc<Core>`。（Rust 无法运行时反射 trait 方法集，所以「方法集恰好等于职责表」不由测试保证，由职责表 + 代码评审保证。）
5. **假件与真 runtime 行为分叉** → 编排单测全绿但真 runtime 下行为不同，测试失去意义。钉在 Task 3 Step 1：假件发出的事件经 `part_to_v1` 转换后的形状，期望值抄自 `tests/e2e_m3.rs:390` 对真 runtime 的断言（跨 crate 无法共享常量，抄成字面量并注明出处）。真 runtime 形状若变而假件未变，e2e 与单测会一个红一个绿。

---

## Task 1: 路由表带元数据

**Files:**
- Modify: `src/direct/rest/mod.rs:99-145`（`handle_rest` 的 `match` 表）
- Test: `src/direct/rest/mod.rs` 的 `#[cfg(test)] mod tests`（现有 18 个测试所在处，新增测试加在此模块内）

**Interfaces:**
- Consumes: 现有 29 个路由 arm 的 handler 签名，全部不变——`misc::path_info() -> (u16, Value)`、`providers::auth_set(core: &Arc<Core>, pid: &str, body: &Value) -> impl Future<Output = (u16, Value)>` 等。
- Produces（Task 2 依赖）：
  - `pub enum Contract { MustBeValidV1, Free }`（`src/direct/rest/mod.rs`）
  - `pub struct Route { pub method: &'static str, pub pattern: &'static [&'static str], pub multi: bool, pub contract: Contract }` —— `multi: true` 表示 `pattern` 最后一段是多值尾段（`todo|diff|children`）
  - `pub const ROUTES: &[Route]` —— 元数据表，供测试遍历；不含 handler 函数指针（handler 分派仍在 `handle_rest` 内，见步骤 3 的理由）
  - `fn match_route(method: &str, segs: &[&str]) -> Option<usize>` —— 返回命中条目的 `ROUTES` 下标

- [ ] **Step 1: 写失败测试——路由表条目数与逐条路径**

在 `src/direct/rest/mod.rs` 的 `mod tests` 内新增。断言 `ROUTES.len() == 29`，且 `ROUTES` 的 `(method, pattern)` 集合逐条等于下表（这是现有 `match` 的完整转录，`_` 表示通配段；29 = 现有 `match` 的 29 个非兜底 arm，`_ =>` 兜底臂不计入）：

```
GET path / GET project/current / GET config/providers / GET provider /
GET provider/auth / GET model/default / GET model / GET experimental/capabilities /
GET experimental/console / GET agent / GET config / GET mcp /
PUT auth/{pid} / DELETE auth/{pid} / PUT provider/{pid}/models/{mid} /
GET session / POST session / GET session/status / GET session/{sid} /
PATCH session/{sid} / GET session/{sid}/message / POST session/{sid}/model /
POST session/{sid}/message / POST session/{sid}/prompt / POST session/{sid}/abort /
GET session/{_}/todo|diff|children / GET permission /
POST permission/{rid} / POST permission/{rid}/reply
```

注意 `GET session/{_}/todo|diff|children` 在现有代码里是**一条** arm 三个尾段，转录成 `ROUTES` 时保持**一条**：`pattern = ["session", "_", "todo"]` 配 `multi: true`，`multi` 标记最后一段是多值尾段（实际匹配 `todo`/`diff`/`children` 三者之一，尾段取值清单写在 `match_route` 里）。拆成三条会改变「一条 arm 三个尾段」的语义边界，且断言数会与现有 arm 数对不上——**选一条 + `multi` 标记**。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test rest::tests::route_table_is_complete --lib`
Expected: FAIL —— `ROUTES` / `Contract` 未定义（编译错误 E0432/E0433）。

- [ ] **Step 3: 定义元数据表与 `match_route`，重写 `handle_rest`**

`handle_rest` 的公开签名**保持不变**：`pub async fn handle_rest(core: &Arc<Core>, method: &str, path: &str, _query: &Value, body: &Value) -> (u16, Value)`。理由：它有 60+ 处调用点（`src/direct/server.rs:164`、`src/direct/rest/mod.rs` 测试、`src/safety/hitl.rs:222/396/405`），改签名会让本任务变成纯 churn。

`ROUTES` 只放元数据（method/pattern/contract），**不放 handler 函数指针**：sync handler 返回 `(u16, Value)`，async handler（`auth_set`、`session_prompt`）返回 future，函数指针类型不同，混在一张 `&[Route]` 里要么装箱要么泛型化，两者都比「元数据表 + `match` 分派」更绕，且元数据表的目的是**让红线名单可被测试遍历**，不是消灭 `match`。

`match_route` 匹配规则（必须与现有 `match` 行为逐条一致）：
- 段数必须相等；`path.split('/').filter(|s| !s.is_empty())` 的现有预处理保持不变。
- `_` 段匹配任意单段。
- 多值尾段（`todo|diff|children`）匹配其中之一。
- **字面量段优先于通配段**：`GET /session/status` 必须命中 `["session","status"]` 而不是 `["session","_"]`。实现方式：匹配时先扫一遍只允许字面量的条目，再扫允许通配的条目；或对命中结果按「字面量段数量降序」取最优。
- 大小写：`method.to_ascii_uppercase()` 的现有预处理保持不变。
- 未命中：`handle_rest` 返回 `(404, json!({"error": format!("no route: {method} {path}")}))`，与现状逐字节一致。

- [ ] **Step 4: 写失败测试——字面量段优先于通配段**

断言 `match_route("GET", &["session","status"])` 命中的条目 pattern 是 `["session","status"]`，**不是** `["session","_"]`；且 `handle_rest(&core, "GET", "/session/status", ...)` 返回的 body 是 `session_status` 的形状（会话计数字段），不是某个不存在会话的 404。

- [ ] **Step 5: 跑测试确认失败，再实现优先级规则使其通过**

Run: `cargo test rest::tests::literal_segment_wins_over_wildcard --lib`
Expected: 先 FAIL（若 Step 3 的实现按表序扫描，`["session","_"]` 在表中靠前时会抢先命中），实现优先级规则后 PASS。

- [ ] **Step 6: 写失败测试——红线遍历**

遍历 `ROUTES`，断言 `Contract::MustBeValidV1` 的条目集合**恰好**等于四条（CLAUDE.md 钉死）：`GET config/providers`、`GET provider`、`GET agent`、`GET config`。断言其余全部条目的 `contract` 是 `Free`。

- [ ] **Step 7: 跑测试确认失败，再给 29 条逐一标注 `Contract`**

Step 3 定义的 `Route` 已含 `contract: Contract` 字段；Step 3 实现时先全部填 `Contract::Free`（让 Step 6 的测试能编译并失败在「集合不等于四条」上，而不是失败在字段缺失上）。本步把四条红线路由改成 `Contract::MustBeValidV1`。

Run: `cargo test rest::tests::contract_redline_set_is_exactly_four --lib`
Expected: 先 FAIL（四条仍是 `Free`），标注后 PASS。

- [ ] **Step 8: 写失败测试——红线 handler 在缺配置时仍 200**

用 `cfg_with_home(tmp_home("redline"), None, "t32")`（`model: None`，即未配置模型）建 `Core`，对四条红线路由逐一 `handle_rest`，断言 status 全是 200 且 body 是合法 v1 形状（`/config/providers` 与 `/provider` 是数组/对象而非 `null`，`/agent` 与 `/config` 含各自必需键）。这条测试同时钉住 Review Focus 第 3 条。

- [ ] **Step 9: 跑测试确认失败，再修 handler 使其通过**

Run: `cargo test rest::tests::redline_routes_are_200_when_model_unconfigured --lib`
Expected: 若现有 handler 在缺模型时已返回 200（很可能，因为现有测试 `rest/mod.rs:252-348` 已覆盖部分），此步直接 PASS——**这不算跳过**：它的价值是把「现有行为恰好正确」变成显式断言，未来有人改成 404 时会红。若确实已 PASS，在提交信息里注明「回归保护，无行为变更」。

- [ ] **Step 10: 写失败测试——未命中仍 404 且文本不变**

断言 `handle_rest(&core, "GET", "/nope/xyz", ...)` 返回 `(404, {"error": "no route: GET /nope/xyz"})`，逐字节比对（现有测试 `rest/mod.rs:358` 已有一条，本条补上**方法大小写混合**的情形：`"get"` 小写输入也返回大写 `GET` 的 404 文本）。

- [ ] **Step 11: 跑测试并跑全量门禁**

Run: `cargo test --lib rest && cargo clippy --all-targets -- -D warnings && cargo fmt --check`
Expected: 全绿。特别确认 `tests/direct_protocol.rs` 全绿（线协议未变）。

- [ ] **Step 12: Commit**

```bash
git add src/direct/rest/mod.rs
git commit -m "refactor(rest): route table with contract metadata, literal segments win"
```

---

## Task 2: `Core` 字段私有 + 能力视图

**Files:**
- Modify: `src/direct/rest/mod.rs:37-52`（`Core` struct 定义与 `pub` 字段）
- Create: `src/direct/rest/state.rs`（`Core` 与 5 个视图 trait 及其 `Core` 实现）
- Modify: `src/safety/hitl.rs:54-156`（`HitlHandler` 构造与字段访问）
- Modify: `src/direct/rest/permission.rs:19/43/53`、`src/direct/rest/sessions.rs`、`src/agent/events.rs`（43 处裸锁中跨模块的部分）

**Interfaces:**
- Consumes: Task 1 的 `Contract` / `ROUTES` / `match_route`；现有 `Core::new` / `Core::settings` / `Core::reload_settings` / `Core::publish` 签名不变。
- Produces（Task 3 依赖）：
  - `pub trait Events { fn publish(&self, etype: &str, data: Value); }`
  - `pub trait SessionStore { ... }`（会话/消息/part 读写，方法集见步骤 3）
  - `pub trait Approvals { ... }`（`pending_perm` / `pending_perm_meta` / `always_allowed`）
  - `pub trait RuntimeCache { ... }`（`agents` / `running` 含取消令牌）
  - `pub trait SettingsView { fn settings(&self) -> Config; fn reload_settings(&self); }`
  - `impl Events for Core`、`impl SessionStore for Core` 等五个 impl
  - `HitlHandler::new(approvals: Arc<dyn Approvals>, events: Arc<dyn Events>) -> Self`

- [ ] **Step 1: 写失败测试——审批模块的构造签名收紧**

Rust 无法在运行时反射 trait 方法，所以「暴露面不过宽」用**构造签名断言**钉住（可执行、且直接对应验收项）：

```rust
#[test]
fn hitl_constructor_takes_views_not_core() {
    // 类型不符则此赋值编译失败 —— 这就是断言。
    let _: fn(Arc<dyn Approvals>, Arc<dyn Events>) -> HitlHandler = HitlHandler::new;
}
```

这条同时钉住 Review Focus 第 4 条（暴露面过宽）与验收项「`HitlHandler` 构造签名不再接受 `Arc<Core>`」。

**不要**试图用运行时测试断言「trait 方法集合恰好等于职责表」——Rust 做不到，写出来会是恒真断言。方法集的正确性由 Step 3 的职责表 + 代码评审保证，不由测试保证。这一点在计划里写明，避免执行者写出假测试。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test rest::tests::approval_view_has_no_session_access --lib`
Expected: FAIL —— `Approvals` trait 未定义。

- [ ] **Step 3: 定义 5 个视图 trait 与 `Core` 的 impl，字段改私有**

`Core` 的 14 个字段全部去 `pub`（`settings` 已是私有）。每个视图 trait 的方法集**只覆盖设计文档的职责表**，不多给：

| 视图 | 方法（仅这些） |
|---|---|
| `Events` | `publish(&self, etype: &str, data: Value)` |
| `SessionStore` | 会话列表/读/写/删、消息 append/读、part 表 insert/读 |
| `Approvals` | `always_allowed_contains` / `always_allowed_insert` / `pending_perm_take` / `pending_perm_meta_take` / `pending_perm_meta_list` |
| `RuntimeCache` | `agent_get_or_insert` / `running_insert` / `running_contains` / `running_cancel_all` / `agent_all` |
| `SettingsView` | `settings(&self) -> Config` / `reload_settings(&self)` |

方法名用动词短语而非字段名，避免视图变成「字段访问器的别名」。`Core` 内部自用的锁**保持原样**（判据：只被一个模块碰的字段不抽接口）——不为了统一而统一。

- [ ] **Step 4: 写失败测试——`HitlHandler` 不再接受 `Arc<Core>`**

新增测试断言 `HitlHandler::new` 的签名是 `(Arc<dyn Approvals>, Arc<dyn Events>)`：用 `let _: fn(Arc<dyn Approvals>, Arc<dyn Events>) -> HitlHandler = HitlHandler::new;` 的类型断言。同时把 `src/safety/hitl.rs:158` 起的 8 个现有测试改为用假件构造（这些测试**断言不变**，只换取材方式）。

- [ ] **Step 5: 跑测试确认失败，再改 `HitlHandler`**

Run: `cargo test hitl --lib`
Expected: 先 FAIL（签名不符），改后 PASS，且 8 个现有 hitl 测试全绿、断言未改。

- [ ] **Step 6: 迁移 43 处裸锁中跨模块的部分**

跨模块的访问点（`src/direct/server.rs`、`src/direct/rest/permission.rs`、`src/direct/rest/sessions.rs`、`src/agent/events.rs`、`src/safety/hitl.rs` 五个文件中互相碰对方字段的那些）改走视图。模块内部自用的保持原样。

- [ ] **Step 7: 跑全量门禁**

Run: `cargo test && cargo clippy --all-targets -- -D warnings && cargo fmt --check`
Expected: 全绿。确认 `tests/direct_protocol.rs` 与 `tests/e2e_m3.rs` 断言未改且全绿。

- [ ] **Step 8: Commit**

```bash
git add src/direct/rest/ src/safety/hitl.rs src/agent/events.rs src/direct/server.rs
git commit -m "refactor(rest): Core fields private, five capability views"
```

---

## Task 3: 回合编排抽 `TurnRuntime` 接口 + 内存假件

**Files:**
- Create: `src/agent/turn.rs`（`TurnRuntime` trait、`TurnStream` 类型别名、`AgentRuntime` 的实现、`run_turn` 主体迁移）
- Create: `src/agent/testing.rs`（`#[cfg(test)]` 或 `pub(crate)` 的内存假件 `FakeRuntime`）
- Modify: `src/agent/events.rs`（`run_turn` / `run_turn_inner` / `finish_*` / `startup_failed` 迁出）

**Interfaces:**
- Consumes: Task 2 的 `Events` / `SessionStore` / `RuntimeCache` / `Approvals` / `SettingsView`；adk 的 `EventStream = Pin<Box<dyn Stream<Item = Result<Event>> + Send>>`（adk-core 3.0 `agent.rs:9`）、`Event::new(invocation_id)`（`event.rs:203`）、`LlmResponse::new(Content)`（`model.rs:1356`）、`Runner::run(&self, UserId, SessionId, Content) -> Result<EventStream>`（adk-runner 3.0 `runner.rs:822`）。
- Produces（Task 4 依赖）：
  - `pub trait TurnRuntime { fn run(&self, text: &str) -> TurnStream; fn set_session(&self, sid: &str); }`
  - `pub type TurnStream = adk::EventStream;`
  - `pub async fn run_turn(rt: Arc<dyn TurnRuntime>, core: Arc<Core>, sid: String, text: String)`
  - `pub struct FakeRuntime { events: Vec<Event>, error_at: Option<usize> }`（测试用）

- [ ] **Step 1: 写失败测试——假件发真 adk 事件，产出与 e2e 同形**

构造 `FakeRuntime` 发两个真 `Event`（`Event::new("inv")` + `llm_response = LlmResponse::new(Content::new("model").with_text("hi"))`），跑 `run_turn`，断言产出的 part 经 `part_to_v1` 转换后的形状（键集合、`type`、`text`）。

**期望值直接抄 `tests/e2e_m3.rs:390` 的 `prompt_drives_tool_card_to_completion` 对真 runtime 断言的形状**，但**不要**试图跨 crate 共享常量——`tests/` 是独立集成测试 crate，`src/` 引不到它。抄成 `src/agent/testing.rs` 里的字面量常量即可，并在常量上方注释注明「取自 tests/e2e_m3.rs:390，真 runtime 下必须同形」。这条钉住 Review Focus 第 5 条（假件与真 runtime 行为分叉）：若将来真 runtime 的形状变了而假件没变，e2e 与单测会一个红一个绿，差异立刻可见。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test agent::turn --lib`
Expected: FAIL —— `TurnRuntime` / `FakeRuntime` 未定义。

- [ ] **Step 3: 定义 `TurnRuntime` trait 与 `AgentRuntime` 的实现**

接口只覆盖 `run_turn` 真正需要的两个方法，**不是** `AgentRuntime` 的完整抽象（设计文档已划清：此接口有第二个实现即假件，满足「trait 形状被第二个实现验证过」；被否决的 Approach C 是没有第二个实现的抽象）。

`impl TurnRuntime for AgentRuntime`：`run` 内部调 `self.runner.run(user_id, session_id, Content::new("user").with_text(text))`，`UserId`/`SessionId` 的构造失败在 `run_turn` 里处理（保持现有 `startup_failed` 路径）。

- [ ] **Step 4: 写失败测试——五个只能靠 e2e 触达的分支**

用 `FakeRuntime` 覆盖：① runtime 装配失败；② adk session 建立失败；③ `UserId` 转换失败；④ 模型流中途错误（`FakeRuntime` 的 `error_at` 注入）；⑤ 令牌在装配期被取消。每个分支断言产出的 part 文本与 `error: true` 标记。

- [ ] **Step 5: 跑测试确认失败，再迁移 `run_turn` 主体**

Run: `cargo test agent::turn --lib`
Expected: 先 FAIL，迁移后 PASS。`run_turn_inner` 的 180 行逐段搬迁，**逻辑不改**——只把 `core.publish` 换成 `events.publish`、`core.messages.lock()` 换成 `SessionStore` 方法、`runtime.runner.run(...)` 换成 `rt.run(...)`。

- [ ] **Step 6: 跑全量门禁**

Run: `cargo test && cargo clippy --all-targets -- -D warnings && cargo fmt --check`
Expected: 全绿。特别确认 `tests/e2e_m3.rs` 五个 e2e 测试全绿且断言未改——它们跑真 runtime，是「假件没有让编排逻辑走样」的证明。

- [ ] **Step 7: Commit**

```bash
git add src/agent/
git commit -m "refactor(agent): TurnRuntime seam, turn orchestration unit-testable"
```

---

## Task 4: 文件拆分（测试随代码走）

**Files:**
- Create: `src/direct/rest/router.rs`、`src/direct/rest/state.rs`（Task 2 已建则并入）
- Create: `src/direct/translate/part_stream.rs`、`src/direct/translate/tool_pairing.rs`、`src/direct/translate/text.rs`
- Create: `src/agent/events/shape.rs`、`src/agent/events/turn.rs`、`src/agent/events/runtime.rs`（若 Task 3 已建 `turn.rs` 则移入此目录）
- Modify: `src/direct/rest/mod.rs`、`src/direct/translate/mod.rs`、`src/agent/events.rs`（改为模块声明 + re-export）
- Delete: 拆分后清空的旧文件

**Interfaces:**
- Consumes: Task 1 的 `ROUTES`/`match_route`、Task 2 的五个视图、Task 3 的 `TurnRuntime`。
- Produces: 无新公开接口——本任务是纯搬运，公开路径通过 re-export 保持不变（`crate::direct::rest::Core`、`crate::direct::translate::PartStream`、`crate::agent::events::part_to_v1` 等调用点不改）。

**当前行数（实测，测试占大头，只搬代码达不到验收标准）：**

| 文件 | 总行 | 代码行 | 测试行 |
|---|---|---|---|
| `src/direct/rest/mod.rs` | 1061 | **146** | ~910 |
| `src/agent/events.rs` | 1222 | 780 | ~440 |
| `src/direct/translate/mod.rs` | 831 | 462 | ~367 |

- [ ] **Step 1: 写失败测试——文件行数上限**

新增一个测试（放 `tests/` 下，如 `tests/source_size.rs`），遍历 `src/` 所有 `.rs`，断言每个文件 `wc -l` < 500。这条把验收标准变成机器可校验。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test --test source_size`
Expected: FAIL，列出超限文件（当前至少 `rest/mod.rs` 1061、`events.rs` 1222、`translate/mod.rs` 831）。

- [ ] **Step 3: 拆 `direct/rest/mod.rs`**

→ `router.rs`（`ROUTES` / `Contract` / `match_route` / `handle_rest`）+ `state.rs`（`Core` 与五个视图，Task 2 已建则并入）。~910 行测试按被测对象分配到 `router.rs` 与 `state.rs` 各自的 `#[cfg(test)] mod tests`。**搬运是允许的，删除或放宽断言是禁止的。**

- [ ] **Step 4: 跑测试**

Run: `cargo test --lib rest && cargo clippy --all-targets -- -D warnings`
Expected: 全绿。`mod.rs` 只剩模块声明 + re-export。

- [ ] **Step 5: 拆 `direct/translate/mod.rs`**

→ `part_stream.rs`（`PartStream`，现有 13 个测试随走）+ `tool_pairing.rs`（`ToolPairing`）+ `text.rs`（`tool_input` / `clean_output` / `fence_for` / `unquote_single`）。`mod.rs` 用 `pub use` 保持 `crate::direct::translate::PartStream` 等路径不变。

- [ ] **Step 6: 跑测试**

Run: `cargo test --lib translate && cargo clippy --all-targets -- -D warnings`
Expected: 全绿，13 个 PartStream 测试断言未改。

- [ ] **Step 7: 拆 `agent/events.rs`**

→ `events/shape.rs`（`part_to_v1` / `emit_text` / `diff_parts` / `route_parts` / `text_of`）+ `events/turn.rs`（Task 3 的编排）+ `events/runtime.rs`（`ensure_runtime` / `ensure_adk_session` / `resolve_effective_model`）。`events` 从文件变目录，`src/agent/mod.rs` 的 `pub mod events;` 不变。

- [ ] **Step 8: 跑行数测试与全量门禁**

Run: `cargo test --test source_size && cargo test && cargo clippy --all-targets -- -D warnings && cargo fmt --check`
Expected: 行数测试 PASS（无文件超 500 行），全量测试全绿。

- [ ] **Step 9: Commit**

```bash
git add src/ tests/source_size.rs
git commit -m "refactor: split rest/translate/agent-events by responsibility"
```

---

## Task 5: `thiserror` 错误分层

**Files:**
- Modify: `src/config.rs:176/212`、`src/config_json.rs:26/75/112/151/181/198`、`src/agent/mod.rs:69`、`src/agent/events.rs:496`、`src/mcp/registry.rs:73`、`src/mcp/config.rs:146/156`、`src/safety/regions.rs:53/146`（共 14 处 `Result<_, String>`）
- Create: `src/error.rs`（各模块错误枚举）或每模块内 `pub enum Error`
- Modify: `src/main.rs:37`（`launch() -> Result<i32, String>` **保留 String**，见步骤 3）

**Interfaces:**
- Consumes: Task 1-4 的结构。
- Produces: 每模块 `pub enum Error` + `#[derive(thiserror::Error)]`；`Config::load` 返回 `Result<Config, config::Error>` 等。

- [ ] **Step 1: 写失败测试——错误文本逐字节冻结**

新增测试，对每个会上线的错误路径断言**完整字符串**（不只是前缀）。至少覆盖三条：
- `ensure_runtime` 失败 → part 文本 `❌ agent 启动失败：{err}`（`src/agent/events.rs:359`，全角冒号 `：`）
- 模型流错误 → part 文本 `\n[agent 错误] {err}`（`src/agent/events.rs:766`）
- `config_json` 写盘失败 → `rest_reply` body 的 `error` 字段

**注意陷阱**：`tests/e2e_m3.rs:775` 只断言 `contains("[agent 错误]")`（钉前缀），抓不到全角 `：` vs 半角 `:` 或空格的漂移。所以本测试必须断言**完整字符串**，作为现有 e2e 断言的补强。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test error_text --lib`
Expected: 若现有文本已正确则可能直接 PASS——**这不算跳过**，它的价值是把「现有文本恰好正确」变成显式断言，防 Task 5 改枚举时漂移。若 PASS 在提交信息注明「回归保护」。

- [ ] **Step 3: 定义错误枚举，替换 14 处 `Result<_, String>`**

用 `#[derive(thiserror::Error)]` + `#[error("...: {0}")]`。**`Display` 输出必须复现旧字符串逐字节**，判据是 Step 1 的测试全绿。

`main.rs` 的 `launch() -> Result<i32, String>` 与 CLI 边界**保留 String**（用户可见文本，不是库层错误）。

- [ ] **Step 4: 收敛用户输入路径上的 unwrap**

只收敛用户输入路径（env 变量解析、config.json 解析、CLI 参数）。256 处 `.unwrap()/.expect(` 里大部分是 mutex poisoning 恢复（`unwrap_or_else(|e| e.into_inner())`，已是正确写法）和测试代码，**不动**。CLAUDE.md 的规则是「agent 路径不 unwrap/expect 用户输入」，不是「零 unwrap」。

- [ ] **Step 5: 跑全量门禁**

Run: `cargo test && cargo clippy --all-targets -- -D warnings && cargo fmt --check`
Expected: 全绿。确认 `thiserror::` / `#[derive(Error)]` 在 `src/` 有实际使用（验收项）。

- [ ] **Step 6: Commit**

```bash
git add src/
git commit -m "refactor: layered thiserror errors, wire-visible text frozen"
```

---

## 完成后的验收核对

- [ ] `cargo test` 全绿（含新增的红线遍历、视图暴露面、编排单测、行数上限、错误文本测试）
- [ ] `cargo clippy --all-targets -- -D warnings` 过
- [ ] `cargo fmt --check` 过
- [ ] `tests/direct_protocol.rs` 与 `tests/e2e_m3.rs` **断言未改**且全绿
- [ ] 三个大文件各自降到 500 行以下（按整文件计，含测试）
- [ ] `src/` 里 `thiserror::` / `#[derive(Error)]` 有实际使用
- [ ] `HitlHandler` 构造签名不再接受 `Arc<Core>`
- [ ] 5 个提交，每个独立可编译可测试
- [ ] 未 `git push`（等用户明确要求）