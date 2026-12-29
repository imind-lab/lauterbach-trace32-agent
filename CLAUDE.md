# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## 项目简介

本仓库是 **TRACE32 调试智能体**（trace32 debugging agent）：用自然语言向 agent 下发芯片/嵌入式调试任务，agent 通过 TRACE32 的 MCP server 执行调试工具并回报结果。

**前后端分离**（两个进程，靠一条 NDJSON 管道通信）：

- **前端（TUI）**：依赖 **agent-tui**（opencode v1.19.5 的 fork 裁剪库；git submodule `agent-tui` 钉 tag `v0.1.3`）——TypeScript/TSX + Solid JS 源码，由 **bun 1.4.4** 运行。界面元素、侧栏、对话框、主题、键位表沿用库内源码，见「前端：agent-tui」。
- **后端（agent）**：**Rust** 实现（adk-rust 编排 + lauterbach-trace32-mcp），以**直连 NDJSON 协议**把事件与 REST 应答喂给 TUI 进程，见「直连协议契约」。

交付形态两种，共用同一套 agent 核心与安全策略：

- `trace32-agent`：TUI 主入口（启动器拉起 bun TUI → TUI spawn Rust 后端）。
- `trace32-cli`：无头 CLI（单条 `--one` / 交互式 `/cmd` 直通），供脚本与 CI 使用。

> 仓库在 2026-12-06 从空目录起步。本文件同时充当**起步架构约定**：实现推进时同步修正，避免文档与代码漂移。

## 技术栈与版本约束

| 组成 | 选型 | 约束 |
|---|---|---|
| 前端 TUI | opencode TUI（agent-tui git 依赖：`agent-tui` submodule @ tag `v0.1.3`，opencode v1.19.5 fork） | TS/TSX + Solid；`@opentui/core` / `@opentui/keymap` / `@opentui/solid` **0.9.19**（catalog 钉死）；bun **1.4.4** |
| 后端语言 | Rust **edition 2024** | 工作区 `rust-version = "1.100"`（见下） |
| Agent 框架 | [adk-rust](https://github.com/zavora-ai/adk-rust) 3.0（crates.io `adk-rust`） | 要求 1.95；用 `minimal` + 按需 feature |
| MCP 工具 | [lauterbach-trace32-mcp](https://github.com/imind-lab/lauterbach-trace32-mcp)（Rust，51 个工具 + 2 个 MCP Resources） | 要求 1.100；`publish = false`，未上 crates.io |

后端 MSRV 取 **1.100**：adk-rust(1.95) < lauterbach-trace32-mcp(1.100)。（前端是 TS，不参与 Cargo MSRV；它自己的工具链约束是 bun 1.4.4。）

> 说明：前端「使用 opentui」通过 **npm 包 `@opentui/core` 0.9.19**（由 agent-tui 引入）满足。**不再**把 Rust `opentui` crate 当作 UI 层——Rust crate 无 dialog/toast/主题库，无法复刻 opencode 的界面与交互。

## 前端：agent-tui（git 依赖）

**目标**：界面元素、侧栏分区、对话框族、主题、键位表沿用 agent-tui 库内源码（opencode v1.19.5 行为保持的原样继承），**尽量不改**，只保留一个适配点（见下）。

- 库内包：`agent-tui/packages/{tui,opencode,core,plugin,sdk/js,ui}`（agent-tui 已裁到 6 包）。主仓根 `package.json` 的 `workspaces.packages` **显式列出这 6 包**并把 `workspaces.catalog` 拷到主仓根——bun 对跨依赖的 `workspace:*` / `catalog:` 协议不解析（`github:` git 依赖与 `file:` 本地依赖实测均失败），**消费必须走 workspace member**。
- `agent-tui` 是 **git submodule**（pin tag `v0.1.3`）：新检出先 `git submodule update --init`，再在仓库根 `bun install`。升级 agent-tui：`cd agent-tui && git fetch && git checkout <新 tag>`，核对主仓根 catalog 与 agent-tui 根一致后提交 submodule 指针。**注意主仓根不会拷贝 agent-tui 的 `patchedDependencies`**（本仓不复制 5 个 patch；若新 tag 的修复依赖某 patch，需同步拷贝该 patch 条目）。
- `agent-tui/bunfig.toml` 里配好了 Solid JSX 插件，bun 直接把 TSX 跑起来（**不需要**先编译成 JS/`.exe`）。

**适配点**：`packages/opencode/src/cli/tui/direct.ts` 的 `createDirectTransport()` 里 spawn **Rust 后端可执行文件**（`spawn(T32_BACKEND_BIN ?? "trace32-agent", ["--direct"], { cwd, stdio: ["pipe","pipe","pipe"] })`，stderr→`TRACE32_LOG_DIR/direct.log`、`windowsHide`）。除这行 spawn 外，`direct.ts` 的其余逻辑（hello 超时、rest 关联表、内存 fetch、事件缓冲）不动——NDJSON 线协议由后端保持字节兼容。

> agent-tui 库内 UI 一律不改（主仓不含 UI 源码；若确需改面板，改在 agent-tui 仓，并在此文件记录原因与 diff 面）。

**运行方式**：

- 开发/常规：`git submodule update --init`（仅新检出需要）+ 仓库根 `bun install`，再由启动器执行 `bun src/index.ts attach http://t32.direct`（工作目录 `agent-tui/packages/opencode`）。`http://t32.direct` 是 TUI 进程内的**虚拟地址**，所有请求被 `direct.ts` 的内存 fetch 拦截，不真发网络。
- ~~可选单文件二进制~~：**已废弃**（2026-12-08 随 agent-tui 迁移废除；`tui/build.sh` / `T32_TUI_BIN` 本仓从未实现，仅文档化废弃处理，不再提供）。
- 品牌：当前品牌为 `ImindDebugger 0.1.0`（2026-12-27 按要求从默认中性名改为自有品牌）。改动面位于 agent-tui 仓（升级手册同步记录）：`packages/tui/logo.png`（首页 logo 的 PNG 源图，唯一事实来源）、`packages/tui/src/logo-pixels.ts`（由 `packages/tui/scripts/generate-logo-pixels.py` 从 PNG 降采样生成的真彩色像素数据 `logoImage`）、`packages/tui/src/component/logo.tsx`（`ImageRenderable` 子类把像素数据经 `NativeImage.fromRgba` 喂给官方图像渲染，`protocol="auto"`：支持 Kitty/Sixel 图形协议的终端显示真 PNG，不支持的回退 `blocks` 真彩色块字符 U+2580..U+259F，即「直接显示一张图片」，宽度=输入框 61.8%（黄金比例，2026-12-28）；`go`/`marks` 背景脉冲保留在 `packages/tui/src/logo.ts`）、`packages/tui/src/brand.ts`（`BRAND_NAME`/`BRAND_VERSION`/`BRAND_LABEL`）、`packages/opencode/src/cli/ui.ts`（CLI 品牌常量同步）及测试 `packages/tui/test/brand.test.ts`、`packages/tui/test/component/logo.test.tsx`、`packages/opencode/src/index.test.ts`。`brand.ts` 仍是 TUI 侧品牌唯一来源（`BRAND_NAME`/`BRAND_VERSION`/`BRAND_LABEL` 为编译期常量），别在各组件里散改文案；logo 像素数据改动须重跑生成脚本（`cd packages/tui && python3 scripts/generate-logo-pixels.py`），不手改 `logo-pixels.ts` / `logo.png`。

默认键位、33 个主题 JSON、侧栏 42 列宽度、对话框栈、`prompt.max_width`（默认 75，`auto` = max(75, 70% 终端宽)）、会话标题取首行 30 字等细节**随 agent-tui 源码一起，不再手抄**。需要核对默认值时的唯一事实来源是 agent-tui 的 `agent-tui/packages/tui/src/config/keybind.ts`（leader 默认 `ctrl+x`，超时 2000 ms）与 `config/index.tsx`（`LeaderTimeoutDefault = 2000`）——**不要**在别处另建一份键位表。

## 直连协议契约（后端必须逐字节兼容）

TUI 侧 `direct.ts` 只认一条 NDJSON 管道；Rust 后端必须实现 `direct/` 的**线协议**。这是前后端唯一的耦合面，改动必须两端同步 + 加契约测试。

**帧格式**（每行一条 JSON）：

| 方向 | 帧 | 说明 |
|---|---|---|
| 后端 → TUI | `{"kind":"hello","version":"2"}` | **首帧**。TUI 等它判就绪，15 s 超时（`HELLO_TIMEOUT_MS=15000`）；超时即杀掉子进程。`version` 目前不校验，仅握手确认 |
| 后端 → TUI | `{"kind":"event","frame":{payload:{id,type,properties}}}` | opencode v1 事件形状。**必须**在 hello 后立即发 `server.connected`（缺了界面停在初始渲染），再对每个恢复的会话回放 `session.updated` |
| TUI → 后端 | `{"kind":"rest","id","method","path","query","body"}` | SDK 的每个 HTTP 调用翻译成 rest 命令 |
| 后端 → TUI | `{"kind":"rest_reply","id","status","body"}` | 对应应答；`id` 原样带回 |
| TUI → 后端 | `{"kind":"quit"}` | 优雅退出 |

**硬性约束**（缺一即出错）：

- **stdout 只能写协议帧**。LLM SDK / 任何库的 `print` 落到 stdout 都会打乱帧流。启动第一件事把 **fd1 重定向到 NUL**，只保留一个私有 fd 写帧（`dup(1)` → `dup2(devnull,1)`，所有协议写走私有 fd + 一把锁）。Rust 对应 `libc::dup` / `dup2`。
- **stderr 是审计通道**：每条 `rest` 帧处理后写一行 `[direct] rest {METHOD} {path} -> {status}` 到 stderr（TUI 侧接到 `TRACE32_LOG_DIR/direct.log`，不影响渲染），排查 TUI 实际请求过哪些端点全靠它；不写协议帧。
- **stdin 逐行 UTF-8 解码**：Windows 中文系统文本层按 GBK 解码会把「寄存器」解成乱码，坏字节变孤立 surrogate 再编码会崩。用原始读 + 强制 UTF-8（坏字节以 U+FFFD 顶替，不抛异常、不断帧流）。
- **坏帧忽略、单帧异常隔离**：一条命令帧抛错不能杀死后端；带 `id` 的 rest 帧仍回 `status:500`（TUI 侧在等应答，不回就挂到超时）。
- **REST 形状红线**（TUI SDK 信任 200 响应体）：`/config/providers`、`/provider`、`/agent`、`/config` **必须**返回 200 的合法 v1 形状（bootstrap 用 `throwOnError` 调它们，任一非 2xx 直接致命退出）；**未实现的路由宁可 404 也不要回 200 空对象**——404 时 SDK 结果无 `data` 键、TUI 可选链安全短路，而 200 + 非数组会让 `findLast` 在真值对象上抛 `TypeError` 杀死整个 TUI。`/experimental/capabilities`、`/experimental/console` 例外（TUI 侧有 catch，404/缺省均可）。
- **超时**：`REST_TIMEOUT_MS=30000`（TUI 侧计时）；后端处理慢于 30 s 会被判超时。
- **优雅收尾**：`quit` 或 stdin EOF 都要落盘状态、取消在飞回合、回收 MCP 子进程，否则每次退出泄漏一个 broker。

**环境变量**（launcher 注入，见下）：

| 变量 | 作用 |
|---|---|
| `T32_DIRECT_BACKEND=1` | 让 `attach` 走直连运输层（`cli/tui/direct.ts`），不走 HTTP |
| `T32_BACKEND_BIN` | Rust 后端可执行文件路径（适配后的 `direct.ts` spawn 用；不设则用 PATH 上的 `trace32-agent`） |
| `T32_DIRECT_CWD` | 后端工作目录（TUI workspace，`mcpServers.json` 相对它解析） |
| `T32_TUI_BIN` | **已废弃**（文档化废弃：单文件二进制随 agent-tui 迁移废除，本仓从未实现）；启动器固定走 `bun src/index.ts` |
| `T32_SERVERS` | MCP 配置路径 |
| ~~`T32_PROFILE`~~ | **不存在**（2026-12-29 文档修正）：后端只读 `TRACE32_PROFILE`（见下表）。此前本行把 `T32_PROFILE` 写成权限档位，照它设的运维会**静默留在 `readonly`**。要么改文档（本行），要么让代码也认 `T32_PROFILE` —— 选前者：`T32_*` 前缀在本仓专指「传给 broker 的连接参数」，档位属于 `TRACE32_*` 家族，加别名会让两套命名彻底混掉 |
| `TRACE32_LOG_DIR` | 后端 stderr 日志目录（`direct.log`，TUI 全屏绘制，stderr 不能进终端） |
| `T32_DIRECT_STATE` / `TUI_STATUS` | per-workspace 状态（同机并发实例隔离；`TUI_STATUS` 是 agent-tui 通用化后的名字，原名 `T32_TUI_STATUS`） |

## 架构与进程模型

```
trace32-agent（启动器）
  └─ exec: bun src/index.ts attach http://t32.direct   （工作目录 agent-tui/packages/opencode）
       │
       │  TUI 进程内 @opentui/core 渲染；direct.ts 拦截所有 fetch
       │
       ▼ spawn(T32_BACKEND_BIN, ["--direct"])  ← 唯一适配点
┌───────────────────── Rust 后端（trace32-agent --direct）─────────────────────┐
│ tokio runtime                                                                │
│   direct/  帧循环：stdin(rest/quit) → 分派 → stdout(event/rest_reply)         │
│   ├─ stdout 只用私有 fd（fd1 已重定向到 NUL）                                 │
│   ├─ REST 路由 → agent / session / provider / config 语义                     │
│   ▼                                                                          │
│   Runner / LlmAgent ── 事件流 ──▶ 翻译为 v1 event 帧 ──▶ 私有 fd              │
│     │ ToolPolicy / 审批处理器 / 审计                                          │
│     ▼                                                                        │
│   McpToolset（stdio 子进程 或 streamable-http）──▶ lauterbach-trace32-mcp ──▶ TRACE32│
└──────────────────────────────────────────────────────────────────────────────┘
```

- 后端是**独立进程**，不依赖 TUI 的语言/渲染层；TUI 是独立 TS 库（agent-tui），不依赖 Rust。二者只通过 NDJSON 管道通信。
- 后端内部：UI 相关的一切（渲染、按键）都不在 Rust 侧；Rust 只负责 agent、安全策略、MCP、以及把事件翻译成 opencode v1 事件形状喂给 TUI。

起步模块布局（Rust 侧；新增顶层模块前先确认边界）：

```
src/
  main.rs              # trace32-agent：默认=启动器（起 bun TUI）；--direct=直连后端模式
  bin/trace32-cli.rs   # trace32-cli：无 TUI，stdin/stdout 交互，--one/-y
  direct/              # NDJSON 直连后端：帧循环、stdout 私有 fd、REST 路由、事件翻译
  agent/               # adk 装配：LlmAgent/Runner、prompt、session、事件翻译、子 agent
  mcp/                 # mcpServers.json / config.json mcp 回退解析、connector、工具分类
  safety/              # profile、ToolPolicy、regions、approval、audit
  config/              # CLI 参数 + env + 配置文件解析与优先级
  config_json/         # 同上；write.rs 原子写盘、parse.rs 解析
agent-tui/       # agent-tui 前端库（git submodule @ tag v0.1.3，bun workspace member）——尽量不改
  packages/tui/src/    # 界面源码：routes / feature-plugins/sidebar / ui(dialog*) / config/keybind.ts / theme
  packages/opencode/src/cli/tui/direct.ts  # 直连运输层（仅适配 spawn 那一行）
```

## MCP 集成契约（这些点必须按实际行为来）

- **连接方式 config-driven，两种都支持**：`stdio`（agent spawn broker 子进程并负责生命周期）或 `streamable_http`（连已在运行的 URL）。`mcpServers.json` 用 `transport` 字段驱动：`stdio` + `command` 数组，或 `streamable_http` + `url`（同时容忍 `{"mcpServers": {...}}` 包装、`env`/`environment` 与 `headers`）；`config.json` 的 `mcp.<server>` 用 `type: "local"` / `"remote"`。对应 adk-tool 的 `McpToolset` + `TokioChildProcess`（feature `mcp`）或 `McpHttpClientBuilder`（feature `mcp-http`）。
- **MCP 配置回退链**：`T32_SERVERS`（默认 `<cwd>/mcpServers.json`）文件存在优先；默认文件名不存在时依次回退 `~/.trace32-agent/config.json` 的 `mcp` 对象（存在即用，空对象也停止回退）→ `~/.trace32-agent/mcpServers.json`。自定义文件名不存在直接报错不回退。stdio server 的显式 `env`/`environment` 注入子进程；`T32_HOST` / `T32_PORT` / `T32SYS` / `T32_SYS`（及可选 `T32_HINTS`）作为缺省注入，不覆盖显式值。
- **broker 当二进制用，不要当库链接**。它是 MCP stdio server（`publish = false`，未上 crates.io）：从 `git@github.com:imind-lab/lauterbach-trace32-mcp.git` 构建/安装后，以 `command` 数组拉起。绕过 MCP 协议直接链接其内部模块会破坏工具契约与错误形状。
- **每个 toolset 必须 `with_name(...)`**：adk 用 toolset 名生成工具来源 `mcp:<name>`，而工具审批/策略可以按来源绑定；两个 server 共用默认名会共享同一身份。
- **工具名精确匹配，注意 `break_`**：执行暂停工具叫 `break_`（Rust 关键字规避），不是 `break`。策略规则、过滤表、测试都写精确名。
- **MCP 工具没有 annotations**：broker 的 schema 未声明 `readOnlyHint` / `destructiveHint`，adk-tool 会把它们全部映射为 `NonIdempotent`。**不能**用 `Tool::effect()` / `is_read_only()` 判只读，分级必须按工具名分类表；表里没有的新工具默认拒绝（fail-closed）。
- **地址语法**：地址参数需要访问类前缀（`D:0x20000000` 数据空间、`P:0x8000` 程序空间）；裸 `0x...` 在要求地址的工具里会被拒绝。保护区判定必须先剥前缀再解析（含 `0x` 下划线分隔与十进制 int 入参的坑）。
- **目标状态语义**：`get_state` 返回 0=stopped / 1=running / 2=halted / 3=background_running；读写内存/寄存器前目标必须是 halted，否则先 `break_`。`run_until` 超时是 `reached=false` 的成功结果，不是错误。
- **错误形状固定**：`isError` + 单条文本块 `{"error": "<category>", "message": "...", "suggestion": "..."}`。不要重新包装或吞掉 `suggestion`。
- **复合工具优先且优雅降级**：`snapshot` / `get_context` / `backtrace` / `disassemble` / `dump_memory_formatted` 等子查询失败只置 null/空集合。提示词应引导模型先用复合工具，减少往返。
- **server instructions 不会自动进模型上下文**：把关键约束（halt-first、复合工具优先、`D:`/`P:` 地址）写进 system prompt；`trace32://hints` 与 `trace32://docs/*` 通过 `McpToolset` 的 `read_resource` 读取后并入，不要假设 broker 的 init instructions 已被注入。

## 安全分级与审批

三档派生工具集 + 审批（README「安全分级」）：

| 档位 | 允许 | 拦截/审批 |
|---|---|---|
| `readonly`（默认） | 只读类 + Docs/Connect 类（见下「分类规则」） | 一切写、断点、执行、Practice |
| `control` | 只读 + 断点/单步/go/run_until/reset_cpu/step/break_ | 写寄存器/内存/变量；Practice；执行类经 HITL |
| `full` | 全部 | `write_register`/PRACTICE 审批；`write_memory_typed`/`write_variable` **仅目标地址落入受保护区才审批**（RAM 放行）；`go`/`run_until` 确认 |

**分类规则（2026-12-29 起，F3）**：`get_` / `read_` / `list_` 等**前缀不再单独决定类别** —— broker 的分类表（`lauterbach-trace32-mcp` `src/catalog/*.rs` 的 `PolicyClass` + `docs/tool-spec.md` §工具分类）是唯一事实来源，精确名命中**先于**前缀规则。最要紧的一条：`get_window_content` 是 **Practice**（它的 `command` 参数是任意 PRACTICE 命令），所以它**不再**在 `readonly` / `control` 档放行。判据钉在 `src/safety/category.rs` 的 `BROKER_PRACTICE` 全量表测试上：broker 的 9 个 Practice 工具一个都不许落 Read 或 Unknown。

**表里的名字与 broker 的对账状态**（2026-12-29 复核）：`reset_cpu` / `manage_instances` 已补进 Exec 表（此前落 Unknown 被硬拒）；`run_lua_script` / `run_skill_script` / `snoop_pc` / `stop_practice_script` 已补进 Practice 表（此前同样不可达）。本仓 `EXEC` 表里的 `reset` **不是** broker 的名字（broker 叫 `reset_cpu`），作为既有约定名保留 —— 多一个 Exec 名不放宽任何档位。以下 5 个名字 broker **根本不暴露**，留在表里是死条目（不放宽档位，但会误导读者）：`clear_breakpoint`、`record_experience`、`write_project_file`、`trace32_read_doc`、`trace32_read_hints`。**尚未删除**：删条目属于行为变更，需要单独一轮带测试的改动，不在本波文档修正范围内。

实现要点：

- 用 adk 的统一治理路径：`ToolPolicy`（默认拒绝）做分级，`RunConfig::tool_confirmation_handler` 或 `ToolConfirmationRequest` + `RunConfig::tool_approval` 做人在回环。adk 保证策略覆盖 transfer 目标与 `AgentTool` 内部调用，所以子 agent 不用另写一套门禁。
- **保护区地址区间判定超出自带 `DeclarativePolicy` 的表达力**（`ArgPredicate` 只有等值/集合/前缀/数值上限/域名），需要实现自定义 `ToolPolicy::evaluate`（或 `BeforeToolCallback`），内部复用 `parse_address` / `is_protected`。阈值与错误信息写测试钉死。
- **审批是暂停-恢复，不是阻塞弹窗**：审批请求以 opencode v1 事件帧（permission 事件）形式喂给 TUI；TUI 侧的审批对话框（once / always / reject）随 TUI 源码继承，用户回执经 REST 命令回到后端。`always` 落成 standing rule / `ApprovalStore`，`reject` 必须带原因让模型改路。审批超时默认拒绝（`deny_on_confirmation_timeout = true`）。
- 同一轮内「同工具 + 同参数」复用上一次决策，不重复弹窗；不同参数仍需确认。
- 审计是 opt-in：`TRACE32_AUDIT` 为真值时写当前目录 `trace32_audit.jsonl`，为路径时写该路径；拒绝含 `..` 的相对路径。每条记录含工具名、裁剪后的参数、决策、结果或错误。

## 配置与环境变量

统一用户配置文件是 `~/.trace32-agent/config.json`（opencode 风格，完整示例 `config.example.json`，规格 `docs/specs/2026-12-27-config-json-unification.md`）。后端读写同一份文件：

- **读**：容忍 BOM；缺失/损坏/非对象按空对象。模型/provider 段为顶层 `model`（`"<pid>/<mid>"`，`#variant` 剥离；裸模型名 + 唯一 provider 段自动选中）、可选 `providerName`、`provider.<pid>.{name,options.{baseURL,apiKey},models.<mid>}`（模型条目带 `name` 及模型级默认键 `temperature=0.6, topP=0.95, topK=null, reasoning=true, reasoningEffort="medium"`）。只采用选中 provider 的 options；旧扁平键仍兼容。
- **写**：`src/config_json/write.rs` 提供 `save_provider_api_key` / `save_provider_models`（键级合并 + 补模型默认五键）/ `remove_provider_api_key` / `set_default_model` / `ensure_model_level_defaults`（直连后端启动时补齐既有模型条目，幂等）；写 `config.json.tmp` 后原子 rename、2 空格缩进保留中文与未知键。TUI 的 `PUT /auth/{pid}`、`PUT /provider/{pid}/models/{mid}`、自动发现 `{baseURL}/models`、会话模型切换（`POST /session/{sid}/model` 与 prompt body.model）落盘后 `Core.reload_settings()`；每回合按会话模型从 config.json 构建有效模型，runtime 按 `(model, baseURL, apiKey)` 缓存键重建。
- **MCP**：回退链与 `config.json` 的 `mcp` 段（`type: "local"` / `"remote"`）见「MCP 集成契约」。
- **解析优先级**（高 → 低）：真实环境变量 > `TRACE32_ENV_FILE` > `./.env` > `~/.trace32-agent/config.json` > `~/.trace32-agent/.env`。CLI 参数覆盖以上全部（连接类参数优先于环境变量）。`mcpServers.json` 存在时优先于 `config.json` 的 `mcp` 段（详见回退链）。

| 变量 | 默认 | 说明 |
|---|---|---|
| `TRACE32_PROFILE` | `readonly` | `readonly` / `control` / `full` |
| `TRACE32_MODEL` | — | 模型 id（未配置时 UI 显示「未配置模型」，提交指令引导去配置，不当作错误） |
| `TRACE32_MODEL_PROVIDER` | — | `provider/model` 的 provider 段 id |
| `TRACE32_PROVIDER_NAME` / `TRACE32_MODEL_NAME` | — | provider / 模型显示名覆盖 |
| `TRACE32_OPENAI_BASE_URL` | `http://localhost:8000/v1` | OpenAI 兼容端点（vLLM/sglang/Ollama/LM Studio） |
| `TRACE32_OPENAI_API_KEY` | `local` | 端点 key |
| `TRACE32_REGIONS` | 内置 STM32-like 表 | JSON 数组 `[{start,end,access,name?}]`，`access ∈ {ro,rw,flash,reserved}`，用户项优先、部分覆盖时默认项保留 |
| `TRACE32_AUDIT` | 关闭 | 审计 JSONL 路径或真值 |
| `TRACE32_REPORTS_DIR` | 关闭 | 报告/备忘目录（开启后 `write_report`/`write_memo` 钉死在该目录及 `memos/` 子目录） |
| `T32_HOST` / `T32_PORT` / `T32_PROTOCOL` | `localhost` / `20000` / `TCP` | 传给 broker 的连接参数 |
| `T32SYS` | `~/t32` | TRACE32 安装目录（PDF 文档、`,.per`） |
| `T32_HINTS` | — | 调试提示文件或目录（目录读其中的 `AGENTS.md`），作为 `trace32://hints` |
| `TRACE32_ENV_FILE` | — | 显式指定唯一 `.env`，跳过搜索链 |

前端/直连专用变量（`T32_DIRECT_BACKEND` / `T32_BACKEND_BIN` / `T32_DIRECT_CWD` / `TRACE32_LOG_DIR` 等；`T32_TUI_BIN` 已废弃）见「直连协议契约」表。

模型侧用 adk 的 `OpenAICompatible`（`OpenAICompatibleConfig::new(key, model).with_base_url(url)`）覆盖本地/兼容端点；云端模型按 adk 的 provider feature 接入。**不要**为了统一端点自己写 HTTP 客户端。

## 常用命令

```bash
# 后端（Rust）
cargo build                      # 构建
cargo run -- --direct            # 以直连后端模式运行（由 TUI spawn）
cargo run --bin trace32-cli -- --one "读一下 0x20000000 的 16 字节"   # 无头 CLI
cargo test                       # 单元 + 集成（无需真实硬件）
cargo test direct_protocol       # 按名字过滤
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo deny check licenses        # 依赖许可门禁（需安装 cargo-deny）

# 前端（agent-tui，bun 1.4.4）
git submodule update --init                     # 拉取 agent-tui（tag v0.1.3，仅新检出需要）
bun install                                     # 根 workspace 安装依赖（含 agent-tui 6 包）
cd agent-tui/packages/opencode && bun src/index.ts --version   # 冒烟：跑得起来
bun src/index.ts attach http://t32.direct       # TUI 本体（工作目录 agent-tui/packages/opencode）
# （单文件二进制已废弃，见「前端：agent-tui」）

# 端到端
trace32-agent --profile readonly --servers mcpServers.json   # 启动器拉起 TUI → spawn 后端
```

获取 broker（二选一）：

```bash
# A. 从 git 构建安装（得到 lauterbach-trace32-mcp 可执行文件）
cargo install --git git@github.com:imind-lab/lauterbach-trace32-mcp.git
# B. 本地检出构建，再把二进制路径写进 mcpServers.json 的 command
cargo build --release --manifest-path /path/to/lauterbach-trace32-mcp/Cargo.toml
```

真实硬件联调（默认 `#[ignore]`，常规 `cargo test` 不碰硬件）：

```bash
TRACE32_E2E_REALHW=1 cargo test --test e2e_realhw -- --ignored --nocapture
```

## 开发方法（强制：规格驱动 + TDD）

本项目**必须**采用规格驱动开发（Spec-Driven Development）与测试驱动开发（TDD）。这不是建议，是提交门槛的一部分；任何实现工作（新功能、修 bug、重构）都走同一条流水线：

1. **规格先行（Spec）**：动手写代码前，先把行为规范写清楚——
   - 后端工具行为以 broker 的 `docs/tool-spec.md` 为准，线协议以 `docs/protocol-spec.md` 为准；直连帧协议以本文件「直连协议契约」为唯一事实来源。
   - 每个新功能先落设计：输入/输出形状、错误语义、与规格的行文对照、验收标准；写进实现处注释或本文件后再编码。
   - 规格有歧义时，先对照真实 TRACE32 行为确认，**不凭猜测实现**。
2. **测试先行（Red）**：先写失败测试，并用 `cargo test` 确认它真的失败（红）。纯逻辑（地址/保护区解析、工具分类、profile 派生、审批去重、审计裁剪、帧编解码、v1 事件翻译）**必须有**单元测试。
3. **最小实现（Green）**：写最小实现让测试通过（绿），不引入未要求的特性。
4. **重构（Refactor）**：在测试保护下消除重复、整理结构、补注释。
5. **回归保护**：任何行为变更必须同步伴随测试变更；不许先写实现再补测试，也不许测试未变就改行为。

例外仅限依赖真实 TRACE32 硬件的路径（连接握手、`run_until` 轮询等），不纳入自动化测试，需真实环境联调；这类路径的纯逻辑部分仍要被函数级测试覆盖。

## 测试策略

- **直连协议契约测试（最重要）**：写一个假 TUI（或直接驱动后端二进制），断言首帧 `hello`、`server.connected` + 会话回放、`rest`→`rest_reply`（含 `id` 关联）、坏帧忽略、单帧异常回 500、`quit`/EOF 优雅退出、stdout 杂 print 不进帧流。REST 形状红线（`/config/providers` 等 200 合法、未实现路由 404）单独断言。
- **纯逻辑必须有单元测试**：地址/保护区解析、工具分类、profile 派生规则、审批去重、审计裁剪、v1 事件翻译。
- **前端**：agent-tui 自带 `agent-tui/packages/tui/test`；如改面板（须在 agent-tui 仓），用其测试框架断言渲染，不要另造 mock 层。默认键位/主题以 agent-tui 源码为唯一事实来源，不手抄快照（若要冻结对照，从 `config/keybind.ts` 生成）。
- **MCP 集成用测试桩**：在 `tests/` 或 `examples/` 放一个最小 stdio MCP server（dev-dependency 启用 `rmcp` 的 server feature），模拟 51 工具中的读/写/错误/超时分支，驱动真实 `McpToolset` + `Runner`，断言策略与审批路径。真实 TRACE32 只做 `#[ignore]` 联调。
- **契约测试**：`mcpServers.json` 形状、配置优先级、错误 JSON 形状、`break_` 等精确工具名，用冻结断言钉住；新增工具或改分类表必须同步更新。

## 开发约定

- **规范先行 + TDD（强制）**：严格遵循上文「开发方法」：Spec → Red → Green → Refactor，先写失败测试再实现，行为变更必带测试变更。
- **前端尽量不动 agent-tui 源码**：主仓只消费 git 引用；确需改面板，改在 agent-tui 仓（升级手册记录 diff 面），并在此文件记录。直连适配只允许改 `direct.ts` 的 spawn 那一行。
- **提交门槛**：`cargo test` 全绿 + `cargo clippy --all-targets -- -D warnings` + `cargo fmt --check` 三者通过才算完成；动了前端则 `bun install` + TUI 冒烟通过。
- **禁止自动 `git push`**：可以本地 commit，只有用户明确要求时才推送。
- **署名**：`Cargo.toml` 的 `authors` 只写真实人类作者（`cargo new` 的默认作者字段要检查）。Claude / Claude Code 及任何 AI 工具**不得**出现在 `CONTRIBUTORS.md`、README 的 Contributors、`authors`，或 git 提交的 `Co-Authored-By` / 生成声明中。
- **不引入的东西**：把 Rust `opentui` crate 当 UI 层（前端是独立 TS 库 agent-tui）、web server 监听端口（直连只有一对管道，无 REST/SSE 对外）、对 broker 内部模块的直接链接、在协议帧写路径外碰 stdout。
- **出错处理**：库层用 `thiserror` 分层错误；agent 路径不 `unwrap`/`expect` 用户输入；MCP 的结构化错误原样传给模型，不吞 `suggestion`；策略拒绝要给出可操作原因。

## 相关链接

- lauterbach-trace32-mcp: https://github.com/imind-lab/lauterbach-trace32-mcp
- 前端 TUI: agent-tui（https://github.com/imind-lab/agent-tui，opencode v1.19.5 fork）；opentui npm 包 `@opentui/core` 0.9.19
- opentui 文档: https://opentui.com/docs
- adk-rust: https://github.com/zavora-ai/adk-rust ／ https://docs.rs/adk-rust
