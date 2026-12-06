# M3 设计：接线 LlmAgent + MCP toolset（直连后端异步化）

日期：2026-12-06
状态：待审批
作者：Daniel Song（设计过程与 Claude Code 协作）

## 意图（Intent）

让 `POST /session/<id>/message` 从 M1 的「回显用户消息」变成**真实 agent 回合**：
adk-rust LlmAgent + Runner 驱动 LLM 推理，通过 MCP toolset 执行 TRACE32 调试工具，
按安全分级（readonly/control/full）+ 人在回环（HITL）治理，并把回合全过程以
opencode v1 事件帧实时流回 TUI（会话状态行、消息、工具卡片、审批弹窗）。

最终验收：在真实 TUI 里输入「dump 16 bytes at D:0x20000000」→ 界面看到
⚙ 工具卡片（running → completed）→ 模型给出总结 → 状态行 spinner 停止。

## 目标（M3 in）

1. **直连后端全 tokio 异步化**（用户已选 1A）：帧循环不阻塞；每回合一个 agent 任务；
   abort 走取消令牌优雅收口。
2. **agent 装配**：单个 `LlmAgent`（无子 agent），`OpenAICompatible` 接本地端点
   （`TRACE32_OPENAI_BASE_URL` 默认 `http://localhost:8000/v1`，本机 MLX 端点已在跑，
   模型 `TRACE32_MODEL` / `TRACE32_MODEL_PROVIDER` 配置）。
3. **MCP 集成**：解析 `mcpServers.json`（`stdio` + command 数组 / `streamable_http` + url 两种
   transport）；每 server 一个 `McpToolset` 且 **`with_name(server 名)`**；broker 当二进制
   子进程拉（`TokioChildProcess`）；工具名精确匹配（注意 `break_`）。
   **启动时拒绝重叠配置**（用户已拍板）：连接前先校验跨 server 工具名重叠——adk 3.0
   跨 toolset 重名会让 `LlmAgent::resolve` 每次回合硬失败，所以启动即拒。错误消息列出
   冲突 server 与工具清单（如「server B 与 server A 暴露同名工具 [get_state,
   read_memory, …]，已拒绝启动。同一 broker 只需配一个 transport。」），退出码非 0。
4. **安全治理**：自定义 `ToolPolicy::evaluate`（三档 profile 派生自 M1 的
   `classify_tool` + `tiering::apply_profile`；保护区判定用 `regions::parse_address` /
   `is_protected`，支持 `D:`/`P:` 前缀）；未知名工具 fail-closed。
5. **HITL 审批闭环**：`ToolConfirmationHandler::decide` → `permission.asked` 事件帧 →
   等 `POST /permission/<rid>/reply`（once/always/reject 同义词映射）→
   `permission.replied` 下架卡片 → 决策回传 agent；`deny_on_confirmation_timeout = true`；
   always 进常驻允许集合。
6. **v1 事件翻译**：`session.status working/idle`、`session.idle`、`message.updated`、
   `message.part.updated`；PartStream 语义（相邻 text/reasoning 合并、tool 成对、
   占位 part 生命周期、`[TOOL FAILED]` 错误态、`clean_output`）。
7. **系统提示词**：halt-first（读前先 `break_`）、复合工具优先、`D:`/`P:` 地址前缀
   等约束写入 system prompt（参考 `agent/prompt.py` 的行为，自写文案）。
8. **模型未配置引导**：不建 agent、不弹错误—— `tui.command.execute {command:"provider.connect"}` + idle。
9. **收口契约**：任何结局（正常/错误/启动失败/取消）都必须补 `time.completed` +
   `message.updated` + `session.status idle` + `session.idle`，TUI 永不悬挂。
10. **测试全用 stub**（用户已选）：stub MCP server（rmcp server feature）+ stub
    OpenAI 兼容 LLM HTTP server；真实 MLX 端点只用于 `#[ignore]` 联调与手动验证。
11. **provider/model 路由配置驱动**（用户已拍板）：`/config/providers`、`/provider`、
    `/model` 从 M1 的硬编码占位（`PROVIDER_ID="t32"`、`MODEL_ID="trace32"`，见
    `src/direct/shape.rs` / `rest/providers.rs`）改为读 `Settings`：provider id/label 取
    `TRACE32_MODEL_PROVIDER`（缺省 `openai`），model id 取 `TRACE32_MODEL`，api url 取
    `TRACE32_OPENAI_BASE_URL`。这样 TUI 提交 prompt 时 body 里的 `{provider, model}`
    与后端实际配置一致，消除「显示与行为分裂」（UI 选择器显示一个实际没用的模型、
    M3 兜底「会话 model 与默认不一致用默认」每次触发）。模型未配置时仍输出合法的
    空 providers 形状（存活 200，不改 REST 形状红线）。

## 非目标（M4 out）

- 子 agent（crash-analyzer / memory-analyst）与 transfer / `transfer_to_agent`
- PlanGate 待办清单门控
- 审计 JSONL（`TRACE32_AUDIT`）与报告/备忘（`TRACE32_REPORTS_DIR`）
- `/models` 弹窗与运行时换模型（`POST /session` body 的 `model` 字段归一化照旧支持，
  agent 侧只认默认模型配置，不实现切换端点；选择器/标签显示的是配置驱动的
  `TRACE32_MODEL_PROVIDER` / `TRACE32_MODEL`，不是弹窗切换）
- `trace32://hints` / `trace32://docs/*` 资源读取与并入（M4 与 T32_HINTS 一起）
- `~/.trace32-agent/config.json` 的 `mcp` 段（只支持 `mcpServers.json`）
- PRACTICE 会话式工具（`practice_*`）的完整语义（按分类表放行/拦截即可）

## 约束（来自 CLAUDE.md，必须逐条守住）

- **stdout 只写协议帧**（fd1 → NUL，私有 fd + 一把锁写帧）——异步化后写帧纪律不变
- **stderr 审计行**：每条 rest 帧一行 `[direct] rest METHOD path -> status`（M2 已建）
- **REST 形状红线**：bootstrap 路由 200 合法形状；未实现路由 404 非 200 空对象
- **REST_TIMEOUT_MS = 30000**：message POST 必须立即 200（消息被接受），事件随后流式到达
- **TDD + 规格驱动**：行为变更必带测试；提交门槛 test + clippy + fmt
- **MCP 工具无 annotations**：分级按工具名分类表，fail-closed，不信任 effect()/is_read_only()
- **错误形状固定**：`{"error","message","suggestion"}` 原样传模型，不吞 suggestion
- **复合工具优先优雅降级**：子查询失败置 null/空集合

## 已确认的 adk-rust 3.0 API 事实（读源码核实，设计据此写）

- feature 组合：`default-features = true`（=minimal）+ `mcp` + `openai`（`mcp-http` 拉 mcp）。
- `LlmAgent::builder().new(name).model(Arc<dyn Llm>).instruction(...).toolset(Arc<dyn Toolset>)`
  （+`.sub_agent` M4 用）→ build。
- `OpenAICompatibleConfig::new(api_key, model).with_base_url(url)` ← CLAUDE.md 描述与 3.0 一致。
- `McpToolset::new(().serve(TokioChildProcess::new(Command)).await?)` + `.with_name(name)`；
  `Toolset` trait：`name() / tools(ctx) / close()`。
- `RunnerConfig { app_name, agent: Arc<dyn Agent>, session_service: Arc<dyn SessionService>,
  tool_policy, run_config, ... }`；`Runner::builder()` 编译期安全构造；
  `runner.run(user_id, session_id, Content)` → `RunnerInvocation::into_events()` → EventStream。
- `Event { llm_response: LlmResponse { content: Option<Content> (累积 parts), partial,
  turn_complete, ... }, actions: EventActions { tool_confirmation: Option<ToolConfirmationRequest>,
  tool_confirmation_decision, ... } }`——**content.parts 是累积快照**，翻译器做状态差分。
- Part：`Thinking{thinking}` / `Text{text}` / `FunctionCall{name,args,id}` /
  `FunctionResponse{function_response:{name,response}, id}` / InlineData / FileData / …。
- `RunConfig`：`tool_policy: Option<Arc<dyn ToolPolicy>>`（自定义 evaluate）、
  `tool_confirmation_handler: Option<Arc<dyn ToolConfirmationHandler>>`、
  `tool_confirmation_timeout: Duration`、`deny_on_confirmation_timeout: bool`（3.0 字段名，
  CLAUDE.md 写的 `tool_approval` 字段不存在，按 3.0 来）。
- `ToolPolicy` trait：`async fn evaluate(&ToolPolicyRequest) -> PolicyDecision`（+`evaluate_call`）。
- `ToolConfirmationHandler`：`async fn decide(&ToolConfirmationRequest) -> Result<ToolConfirmationDecision>`
  （Approve/Deny）；`ToolConfirmationRequest { tool_name, function_call_id, args, acting,
  origin, evidence }`。
- `adk_session::InMemorySessionService` 可用作 Runner 的会话历史存储（v1 状态仍以 Core 为主）。

## 参考实现契约（v1 事实来源：direct/prompt_runner.py + core.py + parts.py）

- `session.status {sessionID, status:{type:"working"|"idle"}}`——TUI 状态行 **只消费这个**。
- `session.idle {sessionID}`；`message.updated {info}`；`message.part.updated {part}`。
- assistant 消息先建（message.updated）→ 占位 part「⏳ 正在启动 TRACE32 调试智能体…」
  → 连接就绪后占位变「🤔 智能体正在分析…」→ 首条真实内容到达时占位被移除（发空/ignored
  副本清屏）→ 流式 parts → 结束补 `time.completed` + idle。
- 工具 part：`{status:"running", input, title: " "+name, metadata:{}, time:{start}}` →
  `{status:"completed", output, title, metadata:{}, input, time:{start,end}}`；
  输出以 `[TOOL FAILED]` 开头 → `{status:"error", error, ...}`。
- PartStream 合并规则：相邻同类型 text/reasoning 合并成一个 part；``` 开头的输出块不参与
  合并；非文本 part（工具行）打断当前文本块。
- 审批：`permission.asked {id:"per_..", sessionID, permission: tool名, patterns:[args],
  metadata:{message, args}, always:[args]}`；`permission.replied {sessionID, requestID}`；
  同义词映射 once/allow/approve/approved→once，always/allow_always/allowed→always，
  reject/deny/rejected→reject，未知→reject；always 决策把工具名加入常驻允许集合；
  审批超时（默认拒绝）。
- 模型未配置：`tui.command.execute {command:"provider.connect"}`（keymap 注册的命令名，
  带斜杠的 `/connect` 不匹配）+ 直接 idle。
- 错误收口：启动失败/LLM 错误 → 错误 part + `time.completed` + message.updated + idle；
  取消（abort）→ `error = {type:"error", isRetryable:false, state:"aborted",
  message:"用户中止执行"}` + 保留已有 parts + 「⏹ 已取消（用户中止执行）」文本 + idle。
- 完整异常堆栈必须落 stderr（direct.log 收）。

## 方案选择（用户已拍板）

| 项 | 选择 | 理由 |
|---|---|---|
| 异步化 | **1A 全 tokio 重写帧循环** | 与参考 asyncio 同构；abort 自然；无跨线程锁竞争污染 |
| 范围 | in = 上述 10 项 + 第 11 项；out = M4 列表 | 最小可用闭环优先 |
| 测试 | 全部 stub；真实端点仅 #[ignore]/手动 | 确定性 TDD；本机 MLX :8000 已就绪供手动联调 |
| 跨 server 同名工具 | **启动时拒绝重叠配置**（builder 审查问题 1） | adk 3.0 重名工具让 LlmAgent 每回合硬失败；宁可启动报错也不静默坏 |
| provider/model 路由 | **M3 内改为配置驱动**（builder 审查问题 2） | TUI body 携带的 {provider,model} 与后端一致，消除显示与行为分裂 |

## 架构设计

### 模块布局

```
src/
  main.rs                # --direct → tokio runtime 上跑 run_server
  direct/
    server.rs            # async 帧循环：tokio stdin 逐行; rest 处理; 事件泵任务
    core.rs              # 新：共享 Core（锁 + 事件通道 + in-flight 回合 + pending 审批）
    rest/...             # 处理器改 async 签名，访问共享 Core
    translate/           # v1 part 建模：PartStream 等价物、tool 配对、文本差分、占位、clean_output、v1 消息
  agent/
    mod.rs               # assemble：LlmAgent + OpenAICompatible + Runner（惰性构建/会话级缓存）
    prompt.rs            # TRACE32 系统提示词（halt-first、复合优先、D:/P: 前缀）
    events.rs            # adk EventStream → v1 事件帧（差分翻译驱动）
  mcp/
    config.rs            # mcpServers.json 解析（stdio / streamable_http 两种形状）
    registry.rs          # 构建 McpToolset（with_name）、连接、close
                         # 启动校验：跨 server 工具名重叠 → 列冲突清单拒绝启动
  direct/rest/providers.rs # 改：/config/providers、/provider、/model 从 Settings 构造（去硬编码）
  safety/
    policy.rs            # TierPolicy：ToolPolicy 自定义实现（classify + tiering + regions）
    hitl.rs              # ToolConfirmationHandler ↔ permission.asked/replied + pending map + always 集合
tests/
  stub_mcp.rs            # 最小 stdio MCP server（rmcp server feature）：模拟读/写/错误/超时工具
  stub_llm.rs            # 最小 OpenAI 兼容 HTTP server（/v1/chat/completions 脚本化响应）
  e2e_prompt.rs          # 驱动后端二进制：prompt → 工具卡片 → 完成 全链路
```

### 异步帧循环（server.rs 重写）

- `run_server` 上 tokio（multi-thread runtime），`main.rs` 里 `#[tokio::main]` 或
  `Runtime::new().block_on`。
- **stdin 泵**：`tokio::io::stdin()` 逐行（沿用 lossy UTF-8）+ 坏帧忽略 + quit/EOF 收尾。
- **事件泵**：Core 持 `tokio::sync::mpsc` 事件通道 + 一个写帧任务，把 agent 回合产生的
  v1 事件帧写往私有 fd（`WRITE_LOCK` 不变，全异步下仍是唯一写纪律）。
- **REST 处理**：`handle_rest` 变 `async`（涉及审批回执需要 await 路径；其余同步完成）。
  rest_reply 与事件帧的顺序约束：REST 触发的排他事件先 publish 再回 200（沿用现有
  drain-then-reply 语义；事件泵与回复写都走同一把锁，帧级原子）。
- **回合任务**：`POST /session/<id>/message` → 立即 200（返回 user 消息）→
  `agent::run_turn` 任务：建 assistant 消息 + working + 占位 → `runner.run(...)` →
  `select!` 循环（事件 / 取消令牌 / 流结束）→ 收口（成功/错误/取消三路）。
- **abort**：`POST /session/<id>/abort` → 取消对应回合的 `CancellationToken`；
  回合任务在 `select!` 中醒来走取消收口（保留已生成 parts + aborted 标记 + idle）。

### 共享状态模型（core.rs）

```rust
pub struct Core {
    pub sessions: Mutex<BTreeMap<String, Value>>,      // v1 会话（含 model/status）
    pub messages: Mutex<BTreeMap<String, Vec<Value>>>, // v1 消息数组
    pub parts: Mutex<BTreeMap<String, Vec<Value>>>,    // v1 part 数组（消息 id → parts）
    pub agents: Mutex<BTreeMap<String, Arc<AgentRuntime>>>, // sid → 惰性 agent/runner
    pub pending_perm: Mutex<HashMap<String, oneshot::Sender<String>>>, // rid → 回执
    pub pending_perm_meta: Mutex<HashMap<String, Value>>, // rid → permission.asked 形状
    pub always_allowed: Mutex<BTreeSet<String>>,        // 工具名 → 常驻允许
    pub running: Mutex<BTreeMap<sid, CancellationToken>>, // in-flight 回合
    pub events: mpsc::Sender<Value>,                    // → 事件泵
    pub writer: FrameWriter,                            // 私有 fd 写帧
}
```

- `events` 通道由事件泵独占消费；REST 处理器与回合任务都经 `core.publish()` 入队。
- 审批回执：回合任务 await `oneshot`（带 `tool_confirmation_timeout` 超时 → reject）；
  帧循环处理 `POST /permission/<rid>/reply` 时 resolve 对应 oneshot——**帧循环不被阻塞**，
  无死锁。

### agent 装配（agent/mod.rs）

- 惰性：`ensure_runtime(core, sid)`：按会话的 model（body.model 归一化结果，缺省
  `TRACE32_MODEL`）构造 `Arc<dyn Llm>`（OpenAICompatible）→ `LlmAgent::builder()`
  （instruction = 系统提示词，toolset = mcp 注册表构建的所有 McpToolset）→
  `Runner::builder()`（app_name、session_service = InMemorySessionService、tool_policy、
  run_config{ tool_confirmation_handler, tool_confirmation_timeout, deny_on_confirmation_timeout }）。
- 缓存：`agents[sid]`；M3 不实现换模型（会话 model 与默认不一致时用默认并记录说明
  ——实现细节，写日志即可）。
- MCP 连接失败：agent 启动阶段错误 → 启动失败收口（错误 part + idle），不拖垮后端。
- 工具表收集：MCP init 后 `tools()` 返回全量工具；**重叠校验在建 toolset 之前**于
  `registry.rs` 做（每个 server 的 `initialized_tools()` 列表求交集），命中即
  `bail!` 输出冲突 server×工具清单，`trace32-agent` 以非 0 退出码收尾。
  注意：校验发生在连接之后（需要 tool 列表），因此是「配置拒绝 + 干净退出」而非
  「启动前静态拒绝」；同一 broker 双 transport 的典型误配在退出消息里给出指引。

### v1 翻译（direct/translate/ + agent/events.rs）

- 输入：adk Event stream（累积 content）。**差分器**：按事件记录上次已见文本长度/part
  数，只把新增/变更翻译成 v1 更新（文本增量、thinking 增量、新 FunctionCall → 工具
  running part、新 FunctionResponse → 配对 part 完成态）。
- `clean_output` 语义对齐参考（裁剪/压缩规则照抄行为，测试钉死）。
- MCP 错误 → `[TOOL FAILED]` 前缀 → error 态（依据 FunctionResponse.response JSON：
  `isError` 为真或 `content` 内容含错误串——精确判定规则写测试钉死）。
- token 统计：`usage_metadata` → 消息 `tokens` 字段（input/output/reasoning/cache）；
  模型名 → modelID 回填。

### 安全（safety/policy.rs + hitl.rs）

- `TierPolicy { profile, regions, categories }` 实现 `ToolPolicy::evaluate`：
  1. `classify_tool(name, None)` → 未知 → `Deny("未知工具，已拒绝")`（fail-closed）
  2. `tiering::apply_profile(profile, category)` → GateWhen::Never → Allow；
     GateWhen::HITL → `PolicyDecision::RequireApproval(reason)`（已核实：3.0 的
     PolicyDecision 只有 Allow / Deny{reason} / RequireApproval{reason} 三态，
     RequireApproval 即 hold——被治理路径路由到 confirmation handler）
  3. 保护区写判定：`write_memory_typed` / `write_variable` 的目标地址
     `parse_address`（剥 `D:`/`P:` 前缀）→ `is_protected` → 命中则
     `RequireApproval`（RAM 放行 Allow）
- `HitlHandler` 实现 `ToolConfirmationHandler`：`decide()` → `permission.asked` 事件 →
  await 回执 → always 入集合 → `ToolConfirmationDecision`。
- 同一回合内同工具+同参数复用：参考实现是工具名级 always 集合（决策「always」落工具名），
  按参考行为实现；同一回合内不额外去重弹窗（与参考一致，CLAUDE.md「复用上一次决策」
  的语义以参考实现为准）。

### 配置（config.rs 扩展）

- 新增解析：`TRACE32_MODEL`、`TRACE32_MODEL_PROVIDER`、`TRACE32_OPENAI_BASE_URL`
  （默认 `http://localhost:8000/v1`）、`TRACE32_OPENAI_API_KEY`（默认 `local`）、
  `T32_SERVERS`（mcpServers.json 路径，默认 `./mcpServers.json`）。
- `Settings` 提供 `model_configured`（TRACE32_MODEL 非空）供未配置引导。
- 优先级沿用现有链（env > TRACE32_ENV_FILE > ./.env > ~/.trace32-agent/config.json > ~/.trace32-agent/.env）。
- **providers 路由改造**（用户已拍板）：`shape.rs` 的 `PROVIDER_ID`/`MODEL_ID` 常量
  不再作为 `/config/providers`、`/provider`、`/model` 的数据源；三个路由改为接收
  `&Settings` 构造形状：provider `{id, label} = TRACE32_MODEL_PROVIDER`（缺省
  `openai`）、model `{id} = TRACE32_MODEL`、api `{url} = TRACE32_OPENAI_BASE_URL`。
  未配置模型时 providers 为空数组 + 合法默认对象（存活 200），`/models` 弹窗逻辑
  仍归 M4（非目标）。

### 系统提示词（agent/prompt.rs）

自写中文提示词，包含（行为对齐参考）：
- 目标状态语义：读写内存/寄存器前若未 halt 先 `break_`；`get_state` 返回码含义
- 复合工具优先（snapshot / get_context / backtrace / dump_memory_formatted），子查询失败置空
- 地址语法：`D:` / `P:` 前缀，裸 `0x...` 会被拒绝
- `run_until` 超时是 `reached=false` 的成功结果
- 工具错误形状 `{error, message, suggestion}`，suggestion 要随结果回读
- 只读优先：先完成诊断再谈写操作

## 测试策略（全 stub）

| 层 | 内容 |
|---|---|
| 单元 | 翻译差分（文本增量/合并/tool 配对/错误态/占位生命周期/clean_output）；TierPolicy（三档 × 分类 × 保护区 × fail-closed）；HITL（同义词/always 集合/超时拒绝）；mcpServers.json 解析（两种 transport/坏配置/**跨 server 工具名重叠拒绝**——两个 server 配同名工具报冲突清单，配不同工具放行）；config 优先级新增键；providers 路由（配置驱动形状：设/不设 TRACE32_MODEL×TRACE32_MODEL_PROVIDER 各分支形状冻结断言；未配置时空 providers 存活 200） |
| 集成（stub MCP + stub LLM） | 驱动 `trace32-agent --direct` 二进制：prompt → working + message + 占位 → 工具卡片（running→completed）→ 完成收口；审批流（stub LLM 要求写工具 → permission.asked → reply once → 工具执行）；reject 流（模型接受拒绝改路——stub LLM 脚本化）；abort 流（回合中 abort → aborted 收口）；模型未配置流（tui.command.execute）；错误收口（stub LLM 500 → 错误 part + idle） |
| 手动/#[ignore] | 真实 MLX :8000 + 真实 broker（需 `cargo install --git` lauterbach-trace32-mcp）+ 真实 TUI；无硬件时工具调用报错也走通整环 |

- stub LLM：axum（dev-dependency）起 `POST /v1/chat/completions`，按请求序号返回
 脚本化响应（如：第 1 次 → function_call(get_state)；第 2 次 → function_call(read_memory)；
  第 3 次 → 最终文本）。每测试一套脚本。
- stub MCP：rmcp server feature 起 stdio server：`get_state`（返回 0=stopped）、
  `read_memory`（校验 `D:` 前缀，返回固定字节）、`write_memory_typed`（可配受保护区命中）、
  `error_tool`（固定错误 JSON 形状）、`slow_tool`（可配延迟）。
- 验收断言走 NDJSON 帧序列（事件顺序、形状字段、id 关联），沿用 M2 集成测试风格。

## 手动验收清单（M3 完成标准）

1. `cargo test` 全绿（stub 驱动）+ clippy/fmt 干净
2. `TRACE32_MODEL=Qwen3.5-4B-MLX-4bit TRACE32_OPENAI_BASE_URL=http://localhost:8000/v1
   ./target/debug/trace32-agent` → TUI 里输入调试指令 → 工具卡片 + 结果 + 总结，spinner 停
3. readonly profile：写工具被拒并给原因；control：写工具弹审批卡 → once/always/reject 生效
4. 未配置模型（无 TRACE32_MODEL）：弹 /connect 引导，不崩
5. abort：回合中 Ctrl+C 会话中止 → 已取消标记 + idle
6. mcpServers.json 里两个 server（stdio + streamable_http）配**不同工具集**都能注册工具；
   同名工具（如同一 broker 双 transport）→ 启动即拒绝，stderr 报冲突清单、退出码非 0
7. TUI 模型选择器/消息标签显示 `TRACE32_MODEL_PROVIDER`/`TRACE32_MODEL`（配置驱动）；
   未配置时显示「未配置模型」引导而非假模型 t32/trace32

## 风险与未决实现细节（留给 builder）

- adk Event content 累积语义（快照 vs 增量）需首个集成测试实证（写断言前先探针；
  `content_complete` provider 元数据注释「替换累积增量」已暗示是累积，探针钉死精确行为）
- Runner 对 session_service 的要求（InMemorySessionService 需先建会话/身份匹配）——
  探针测试钉死
- 本机 MLX 端点工具调用兼容性（Qwen3.5 系列支持 tool call；若 omlx 有怪癖，
  兜底 `TRACE32_OPENAI_BASE_URL=http://localhost:11434/v1` + qwen3.5:2b）
- messages/parts 的 v1 形状字段随翻译器实现对齐参考（`_v1_message_info` /
  `_v1_part` 的具体字段集）
- 工具输出过大裁剪规则（clean_output 的字符上限）以参考为准