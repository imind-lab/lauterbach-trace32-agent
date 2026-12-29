# TRACE32 Debugging Agent

用自然语言向 agent 下发芯片/嵌入式调试任务，agent 通过 [lauterbach-trace32-mcp](https://github.com/imind-lab/lauterbach-trace32-mcp) 驱动 TRACE32 执行调试工具并回报结果。

**前后端分离**（两个进程靠一条 NDJSON 管道通信）：

- **前端（TUI）**：依赖 [agent-tui](https://github.com/imind-lab/agent-tui)（opencode v1.19.5 的 fork 裁剪库，TypeScript/TSX + Solid，bun 运行，MIT）——以 **git submodule** 引入（`agent-tui`，钉 tag `v0.1.3`），主仓根 `package.json` 用 bun workspace 引用其 6 个包。界面、键位、主题沿用库内源码。
- **后端（agent）**：Rust（adk-rust 编排 + lauterbach-trace32-mcp），以直连 NDJSON 线协议把事件与 REST 应答喂给 TUI。

两种交付形态共用同一套 agent 核心与安全策略：

- `trace32-agent`：TUI 主入口（启动器拉起 bun TUI → spawn Rust 后端）
- `trace32-cli`：无头 CLI（单条 `--one` / 交互式 `/cmd` 直通），供脚本与 CI 使用

## 快速开始

```bash
# 后端（Rust，MSRV 1.100）
cargo build
cargo test                        # 单元 + 集成（stub 驱动，无需真实硬件）

# 获取 MCP broker（二选一）
cargo install --git git@github.com:imind-lab/lauterbach-trace32-mcp.git
# 或本地检出构建，把二进制路径写进 mcpServers.json 的 command

# 前端（agent-tui：git submodule + bun workspace）
git submodule update --init        # 拉取 agent-tui（tag v0.1.3，仅新检出需要）
bun install                        # 根 workspace 安装（含 agent-tui 6 包）
cd agent-tui/packages/opencode && bun src/index.ts --version

# 端到端：启动器拉起 TUI → spawn Rust 后端
trace32-agent --profile readonly --servers mcpServers.json
```

真实硬件联调（默认 `#[ignore]`）：

```bash
TRACE32_E2E_REALHW=1 cargo test --test e2e_realhw -- --ignored --nocapture
```

## 安全分级与审批

| 档位 | 允许 | 拦截/审批 |
|---|---|---|
| `readonly`（默认） | 只读类工具（读内存/寄存器/变量、符号查询、快照、反汇编、backtrace、`ping`） | 一切写、断点、执行、PRACTICE |
| `control` | 只读 + 断点/单步/go/run_until/reset_cpu | 写寄存器/内存/变量；PRACTICE；执行类经 HITL 审批 |
| `full` | 全部 | `write_register`/PRACTICE 审批；`write_memory_typed`/`write_variable` 仅目标地址落入受保护区才审批；`go`/`run_until` 确认 |

**工具名前后缀不决定权限**：分类以 broker（`lauterbach-trace32-mcp`）自己的分类表为准，精确名优先于前缀。例如 `get_window_content` 尽管叫 `get_`，它执行任意 PRACTICE 命令，因此归 PRACTICE 类，在 `readonly` / `control` 档**不放行**。表里没有的工具名一律拒绝（fail-closed）。

受保护区（Flash/RO/reserved，STM32-like 默认表）写拦截、工具分类 fail-closed、审批 once/always/reject。

## 配置

用户级统一配置文件是 `~/.trace32-agent/config.json`（opencode 风格，示例见 [`config.example.json`](config.example.json)）。
后端与 TUI 读写同一份文件：

- **模型/provider**：顶层 `model`（`"<provider_id>/<model_id>"`）、可选 `providerName`，以及
  `provider.<id>.options.{baseURL,apiKey}` 与 `provider.<id>.models.<mid>`（显示名与采样/思考默认键）。
  TUI 的 `/connect` 保存 API key/baseURL、`/models` 弹窗 Add model、自动发现 `{baseURL}/models`
  都会合并落盘到该文件；会话切换真实模型时也会把默认模型更新到这里。写入为原子替换，保留未知键。
- **MCP**：`mcp.<server>` 支持 `type: "local"`（`command` 数组 + 可选 `environment`）或
  `type: "remote"`（`url` + `headers`），`disabled: true` / `enabled: false` 可禁用。

解析优先级（高 → 低）：真实环境变量 > `TRACE32_ENV_FILE` > `./.env` >
`~/.trace32-agent/config.json` > `~/.trace32-agent/.env`。模型相关配置只采用选中 provider 的
`options`；旧扁平键（`model`、`model_provider`、`openai_base_url`、`openai_api_key`）仍兼容回落。

MCP 配置回退链：`T32_SERVERS`（默认 `<cwd>/mcpServers.json`）存在则直接解析；默认文件名不存在时依次
回退 `config.json` 的 `mcp` 段（存在即使用，空对象也停止回退）→ `~/.trace32-agent/mcpServers.json`。
`mcpServers.json` 同时支持 `{"mcpServers": {...}}` 包装与条目 `env`/`headers`。stdio server 的显式
`environment`/`env` 会注入子进程；`T32_HOST` / `T32_PORT` / `T32SYS` / `T32_SYS`（及可选 `T32_HINTS`）
作为缺省注入，不覆盖显式值。

常用变量：

| 变量 | 默认 | 说明 |
|---|---|---|
| `TRACE32_PROFILE` | `readonly` | `readonly` / `control` / `full` |
| `TRACE32_MODEL` | — | 模型 id（未配置时 UI 显示「未配置模型」引导） |
| `TRACE32_MODEL_PROVIDER` | — | `provider/model` 的 provider 段 id |
| `TRACE32_MODEL_NAME` / `TRACE32_PROVIDER_NAME` | — | 模型 / provider 显示名覆盖 |
| `TRACE32_OPENAI_BASE_URL` | `http://localhost:8000/v1` | OpenAI 兼容端点（vLLM/sglang/Ollama/LM Studio） |
| `TRACE32_OPENAI_API_KEY` | `local` | 端点 key |
| `TRACE32_REGIONS` | 内置 STM32-like 表 | 受保护区覆盖 |
| `T32_HOST` / `T32_PORT` | `localhost` / `20000` | 传给 broker 的连接参数 |

## 目录结构

```
src/
  main.rs              # trace32-agent：默认=启动器；--direct=直连后端模式
  bin/trace32-cli.rs   # trace32-cli：无 TUI
  direct/              # NDJSON 直连后端：帧循环、REST 路由、事件翻译
  agent/               # adk 装配：LlmAgent/Runner、prompt、事件翻译
  mcp/                 # mcpServers.json 解析、connector、工具分类
  safety/              # profile、ToolPolicy、regions、approval、audit
  config/              # CLI 参数 + env + 配置文件解析与优先级
  config_json.rs       # ~/.trace32-agent/config.json 读写/模型解析/MCP 转换
agent-tui/       # agent-tui 前端库（git submodule @ tag v0.1.3；bun workspace member）
```

## 相关链接

- agent-tui（前端 TUI 库，opencode v1.19.5 fork）：https://github.com/imind-lab/agent-tui
- lauterbach-trace32-mcp：https://github.com/imind-lab/lauterbach-trace32-mcp
- adk-rust：https://github.com/zavora-ai/adk-rust

## License

Apache-2.0。前端 TUI 依赖 agent-tui（MIT，opencode v1.19.5 的 fork），以 git submodule 引入（`agent-tui`）。