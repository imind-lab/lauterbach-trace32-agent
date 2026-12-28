# 后端结构性重构设计（模块化与可维护性）

日期：2026-12-29
状态：待批准
范围：Rust 后端 `src/`（27 文件 / 8426 行）与 `tests/`（6 文件 / 2157 行）。**不动** agent-tui 前端，**不动** NDJSON 线协议的任何字节。

## 意图与为什么

用户要求「按照智能体开发和 Rust 开发最佳实践对项目进行重构，提升项目模块化和可维护性」，并明确三个痛点**全部**要解决：

1. 改一条 REST 路由要同时读懂 4 个文件。
2. 回合编排逻辑没法单测，只能跑 e2e。
3. 新人看不出模块边界。

侦察确认三个痛点各有独立成因，不是一个问题的三种表现：

**痛点 1 的成因是路由不携带元数据。** `src/direct/rest/mod.rs:99` 的 `handle_rest` 是一张 ~30 分支的 `match (method, segs)` 表。CLAUDE.md 里最关键的红线——「未实现路由宁可 404 不要回 200 空对象；`/config/providers`、`/provider`、`/agent`、`/config` 必须返回 200 的合法 v1 形状」——目前只存在于注释和散落的测试里，**没有任何地方能机器校验**。加路由的人看不到这条红线，红线名单也没有唯一事实来源。

**痛点 2 的成因是编排依赖实体而非接口。** `run_turn_inner`（`src/agent/events.rs:600`）是 180 行 async，直接 await adk Runner、直接 `core.publish`、直接锁 `core.running`。三样依赖全是实体的，没有一样可替换。而纯逻辑（`part_to_v1` / `diff_parts` / `route_parts`，约 240 行）其实已经可测，只是和编排混在同一个 1222 行文件里，从文件结构上看不出哪些能单测、哪些不能。

**痛点 3 的成因是边界画了没人守。** `Core` 14 个字段全 `pub`，5 个文件共 43 处直接 `.lock().unwrap()` 点字段。`HitlHandler::new(Arc<Core>)` 吃整个 `Core`，但实际只碰 `always_allowed` / `pending_perm` / `pending_perm_meta` / `publish` 四样。审批模块因此能碰到 session / part 全部状态。

另有一处与 CLAUDE.md 不符、顺带修掉的既有事实：`Cargo.toml` 声明了 `thiserror = "2.0.21"`，但 `src/` 里**零个 `#[derive(Error)]`、零处 `thiserror::` 引用**——依赖挂着没用。14 处 `Result<_, String>` 手工拼字符串，编译期没有任何东西说明一个错误会经过哪些层。

## 目标

- 路由表成为带元数据的数据结构，红线名单可被测试遍历断言。
- 回合编排能在不起子进程的前提下单测。
- `Core` 字段私有，跨模块访问经窄接口，边界由编译器守。
- `thiserror` 真正用于库层错误分层，`Result<_, String>` 在库层清零。

## 非目标

- 不改 NDJSON 线协议的任何字节（帧格式、字段名、顺序、`hello`/`event`/`rest`/`rest_reply`/`quit` 语义全部不变）。
- 不动 agent-tui（submodule），不改 `direct.ts`。
- 不引入 web server、不引入 Rust `opentui` crate、不直接链接 broker 内部模块。
- 不为「将来换 agent 框架」抽象 agent runtime / MCP toolset / 配置源（见下方 Approach C 的否决理由）。
- 不实现 `trace32-cli` 的真实 agent 路径（它是 M1 占位符，`--one` 只打印 `[m1] would run:`；补全它是独立功能，不属于本次重构）。

## 反目标（技术上能跑但算失败）

- 为了让编排可测而把 `Core` 拆成一堆 microservice 式的细粒度对象，导致一次回合要在 10 个对象间传递。
- 为了「trait 化」引入只有单一实现的 trait，且该 trait 的形状没有被第二个实现验证过。
- 重构后测试数量减少，或现有 2157 行测试中任何一条被删除/放宽断言来「让它过」。

## 约束

- **提交门槛**：每一步都要 `cargo test` 全绿 + `cargo clippy --all-targets -- -D warnings` + `cargo fmt --check`。
- **TDD 强制**（CLAUDE.md）：先写失败测试并**确认真的失败**，再实现。重构的每一阶段都是行为保持的，因此新测试断言的是「新结构下的既有行为」，而不是新行为。
- **线协议逐字节兼容**：`tests/direct_protocol.rs`（488 行）是契约测试，任何一帧变化都会红。
- **MSRV 1.100 / edition 2024**。
- **不得**在协议帧写路径外碰 stdout；stderr 是审计通道。
- 已知既有 flaky：`tests/e2e_m3.rs::abort_during_slow_turn_marks_aborted` 在全量 `cargo test` 下偶发帧流超时（15s）。这不是本次重构引入的，但按用户拍板**严格门禁**：红了阻塞提交，须先排查是回归还是 flake（见验收）。

## 方案（已选定：B 边界化重构）

### A. 纯结构重排（否决）

`events.rs` 拆 `shape`/`turn`，`rest/mod.rs` 拆 `router`/`state`，`translate` 拆三块。零行为变更，测试原样通过。

否决理由：便宜、风险低，但**三个痛点一个都没真正解决**——路由表仍无元数据，`run_turn` 依赖的仍是实体，字段仍全 `pub`。痛点从「读不懂」变成「文件小了但还是要读四个」。

### B. 边界化重构（**选定**）

A 的拆法 + 三件事：路由表带元数据、编排抽窄接口、`Core` 字段私有加能力视图。每一步行为保持，现有测试是安全网，可分 5 个独立提交推进，任何一步停下都是可交付状态。

### C. 全面 trait 化（否决）

B 的全部内容，外加 agent runtime、MCP toolset、配置源全部抽象成 trait。

否决理由：现在只有一条 agent 路径、一个 adk 版本（3.0）、一个 MCP broker。抽象层没有第二个实现来验证它抽象对了——这是为假想需求付账，且直接撞上反目标第 2 条。若将来真换框架，届时有了 B 的窄接口作为落点，抽象成本比现在低。

## 设计

### 阶段 1：路由表带元数据（解决痛点 1）

**阶段边界**：本阶段不引入阶段 2 的类型。`handle_rest` 的公开签名 `(method, path, query, body) -> (u16, Value)` 保持不变，路由表内部使用 `&Arc<Core>`；阶段 2 再把表内部换成能力视图。这样每个提交都能独立编译、独立过测试。

把 `handle_rest` 的 `match` 表换成静态路由表。每条路由声明：

```rust
struct Route {
    method: &'static str,
    /// 路径模式，段数固定；`_` 表示通配段（如 session/{sid}）
    pattern: &'static [&'static str],
    /// 是否属于 CLAUDE.md「必须 200 合法 v1 形状」红线
    contract: Contract,   // MustBeValidV1 | Unimplemented404 | Free
    handler: fn(&Arc<Core>, &str, &Value) -> RouteResult,
}
```

`handle_rest` 变成：分段 → 查表 → 调 handler；未命中返回 `(404, {"error": "no route: ..."})`，与现状逐字节一致。

**红线名单变成数据。** 新增测试遍历全表：断言 `Contract::MustBeValidV1` 的集合恰好等于 `{GET /config/providers, GET /provider, GET /agent, GET /config}`（CLAUDE.md 钉死的四条），且这些 handler 在缺配置时返回 200 而非 404；断言其余路由的 404 路径不回 200 空对象。这条红线从此机器可校验。

`async` 路由（`session_prompt`、`auth_set`）与 sync 路由的差别用 `RouteResult` 枚举统一（`Sync(Value)` / `Pending(future)`），不让 async 特例渗进表结构。

### 阶段 2：`Core` 拆成能力视图（解决痛点 3）

`Core` 字段全部私有。按实际消费者切窄接口，每个接口只暴露该模块真正需要的能力：

| 视图 | 暴露 | 消费者 |
|---|---|---|
| `Events` | `publish(etype, data)` | 所有模块（已在用） |
| `SessionStore` | 会话/消息/part 的读写 | `rest/sessions.rs`、`agent/events.rs` |
| `Approvals` | `pending_perm` / `pending_perm_meta` / `always_allowed` | `safety/hitl.rs`、`rest/permission.rs` |
| `RuntimeCache` | `agents` / `running`（含取消令牌） | `agent/events.rs`、`rest/sessions.rs` |
| `Settings` | `settings()` / `reload_settings()` | `rest/providers.rs` |

`HitlHandler` 从 `new(Arc<Core>)` 改为只拿 `Approvals + Events`——审批模块从此**编译期就碰不到** session/part 状态。43 处裸锁收敛到接口后面。

现有 43 处 `.lock().unwrap()` 中，跨模块的那些改成走接口；模块内部自用的锁保持原样（不为了统一而统一）。

### 阶段 3：回合编排抽接口（解决痛点 2）

**这个 seam 与被否决的 Approach C 不矛盾，界线在这里划清**：C 否决的是「为假想需求抽象 agent runtime / MCP toolset / 配置源」——那些抽象没有第二个实现来验证。阶段 3 的接口**有第二个实现**（内存假件），且它的存在理由是可测性而非可替换性：假件是接口的第一个真实消费者，它验证了接口形状对不对。这正好满足反目标第 2 条「trait 的形状没有被第二个实现验证过」的反面。

接口只覆盖 `run_turn` 真正需要的能力，**不是** `AgentRuntime` 的完整抽象：

```rust
/// run_turn 对 agent 运行时的全部需求。
trait TurnRuntime {
    /// 启动一次回合，返回事件流。
    fn run(&self, text: &str) -> TurnStream;
    /// 本回合的会话标记（用于 HITL 携带 session id）。
    fn set_session(&self, sid: &str);
}
```

生产实现包 `AgentRuntime`；测试实现是内存假件。**假件发真 adk 事件**（`LlmResponse` 全字段 pub 且有 `LlmResponse::new(Content)`，adk-core 3.0 `model.rs:878/1356`），不引入简化表示层——这样 `events/shape.rs` 的转换逻辑始终对着真 adk 类型测试，不会因为假件用了自定义形状而测了个假东西。

非 runtime 的能力（发事件、存取会话状态、取消令牌）复用阶段 2 的 `Events` / `SessionStore` / token 视图，不在本接口里重复。

这样 180 行编排可单测，覆盖目前只能靠 e2e 触达的分支：runtime 装配失败、adk session 建立失败、`UserId`/`SessionId` 转换失败、模型流中途错误、令牌在装配期被取消。

`events.rs` 同步拆成：
- `events/shape.rs` — 纯转换（`part_to_v1`、`emit_text`、`diff_parts`、`route_parts`、`text_of`）
- `events/turn.rs` — 编排（`run_turn`、`finish_contract`、`finish_cancelled`、`startup_failed`）
- `events/runtime.rs` — 装配（`ensure_runtime`、`ensure_adk_session`、`resolve_effective_model`）

### 阶段 4：文件拆分（痛点 1、3 的结构性收尾）

**测试代码随行**。三个大文件里测试占大头，只搬代码达不到验收标准：

| 文件 | 总行 | 代码行 | 测试行 |
|---|---|---|---|
| `direct/rest/mod.rs` | 1061 | **146** | ~910 |
| `agent/events.rs` | 1222 | 780 | ~440 |
| `direct/translate/mod.rs` | 831 | 462 | ~367 |

`rest/mod.rs` 的代码只有 146 行——`router.rs` + `state.rs` 要降到 500 行以下，那 ~910 行测试必须跟着拆。所以拆分包含测试模块的搬运与分配（`#[cfg(test)] mod tests` 随对应代码走）。**搬运是允许的，删除或放宽断言是禁止的**（见反目标）。

- `direct/rest/mod.rs`（1061 行）→ `router.rs`（表 + 分派）+ `state.rs`（`Core` 与视图）+ 测试按被测对象分配；现有 `misc`/`providers`/`sessions`/`permission` 不动。
- `direct/translate/mod.rs`（831 行，单文件）→ `translate/part_stream.rs`（`PartStream`）+ `translate/tool_pairing.rs`（`ToolPairing`）+ `translate/text.rs`（`tool_input`/`clean_output`/`fence_for`/`unquote_single`），测试随对应结构走。
- `agent/events.rs`（1222 行）→ 阶段 3 的三块。

函数体不改；每搬一个文件跑一次全量测试。

### 阶段 5：`thiserror` 错误分层

库层（`config`、`config_json`、`mcp`、`safety`、`agent`）的 14 处 `Result<_, String>` 换成分层错误枚举，`thiserror` 派生。`main.rs` 与 CLI 边界保留 `String`（用户可见文本，不是库层错误）。

**用户可见的错误文本逐字节冻结。** 非目标冻结了帧格式/字段名/顺序，但没明说 payload 里的字符串内容——而错误字符串确实上线：

- `src/agent/events.rs:359` 的 `format!("❌ agent 启动失败：{err}")` 经 `placeholder_become` 写进 part 的 `text`，随 `message.part.updated` 帧上线。
- `src/agent/events.rs:766` 的 `format!("\n[agent 错误] {err}")` 同样上线，且 `tests/e2e_m3.rs:775` 断言 `part_text(f).contains("[agent 错误]")`。
- `config_json` 的错误经 `auth_set` 变成 `rest_reply` 的 body（`(500, {"error": e})`）。

所以新的 `thiserror` `Display` 实现（含 `#[error("...: {0}")]` 的组合方式）必须复现旧字符串，**逐字节**。判据：`tests/e2e_m3.rs` 全绿且断言未改。注意多数旧字符串是嵌套 `format!("...：{e}")`，改枚举时容易在分隔符（全角 `：` vs 半角 `:`）或空格上漂移——这类漂移测试抓不到（`contains("[agent 错误]")` 只钉前缀），要在实现时逐条对照原文。

不追求「零 unwrap」：256 处 `.unwrap()/.expect(` 里大部分是 `Mutex` poisoning 恢复（`unwrap_or_else(|e| e.into_inner())`，已是正确写法）和测试代码。本次只收敛**用户输入路径**上的 unwrap，其余不动——CLAUDE.md 的规则是「agent 路径不 unwrap/expect 用户输入」，不是「零 unwrap」。

## 交付形态

5 个独立提交，每个都过全部门禁：

1. 路由表带元数据 + 红线遍历测试
2. `Core` 字段私有 + 能力视图
3. 编排接口 + 内存假件 + 编排单测
4. 文件拆分（`rest`、`translate`、`agent/events`）
5. `thiserror` 错误分层

## 留给实现者的判断

- 各视图的具体 trait 名字与方法签名（本设计只钉职责边界，不钉命名）。
- 路由表的通配段匹配细节（现状已有 `("GET", ["session", _, "todo" | "diff" | "children"])` 这种多值段，表结构要能表达）。
- 阶段 2 中哪些锁留在模块内部（判据：只被一个模块碰的字段不抽接口）。
- 阶段 5 中哪些 `unwrap` 属于「用户输入路径」。

## 验收

- `cargo test` 全绿（含新增的红线遍历测试与编排单测），`cargo clippy --all-targets -- -D warnings` 过，`cargo fmt --check` 过。
- **flaky 测试严格门禁（用户拍板，2026-12-29）**：`tests/e2e_m3.rs::abort_during_slow_turn_marks_aborted` 虽是既有 flaky（全量跑偶发帧流超时），但**不豁免**——任何一次红都阻塞提交。红了就停下来排查：先确认是既有 flake 还是本次引入的回归（对照法：在干净树上跑同一测试）；是回归则修复，是 flake 则重跑确认绿后才继续，且每次触发都要在账本记录。不掩盖、不跳过、不 `#[ignore]`。
- `tests/direct_protocol.rs` 与 `tests/e2e_m3.rs` **断言不变**且全绿——它们逐字节钉住线协议，是本次重构「行为保持」的证明。
- 三个大文件各自降到 500 行以下（**按整文件计，含测试代码**——见阶段 4 的行数表），或拆成多个 500 行以下的文件。
- `src/` 里 `thiserror::` / `#[derive(Error)]` 有实际使用。
- `HitlHandler` 的构造签名不再接受 `Arc<Core>`。