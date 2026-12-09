# 提取独立 TUI 库（agent-tui）设计

日期：2026-12-08 · 状态：待评审 · 关联：[M3 里程碑](2026-12-06-m3-agent-mcp-design.md)

## 1. 意图与 Why

当前仓库 `tui/upstream/` 是 opencode v1.19.5 的**全量 vendored 源码**（14 个 workspace 包 / ~39 万行 TS/TSX / node_modules 1.0G），其中 TUI 运行路径只占约 1/8：界面本体 + 直连运输层，其余是服务端（server/llm/provider）、桌面端（desktop）、Web（app/console）、构建设施（sst/flake/install）等。

用户明确：**要有一个可被第二个/未来项目复用的独立 TUI 库**。因此把 TUI 运行路径（含直连宿主）提取为独立 git 仓库 `imind-lab/agent-tui`，当前项目（lauterbach-trace32-agent）改为依赖它，未来项目可直接复用。

## 2. 目标 / 非目标 / 反目标

**目标**
- 独立仓库 `agent-tui`（public，与现仓惯例一致），只含 TUI 运行路径：
  - `packages/tui`（界面本体——**行为保持，允许为裁剪做最小编辑**；见 §4 决策）
  - `packages/opencode` 的直连宿主裁剪（`src/index.ts` 入口 + `cli/` 的 attach/tui/layer/direct 等直连相关 + `config/tui.ts` + 其 import 树）
  - `packages/core` 的 6 个叶子子模块（open / installation/version / flag / global / util/glob / util/flock，共 ~570 行，已实证不触碰服务端代码）
  - `packages/sdk/js`（v2 client 生成码，唯一 npm 依赖 cross-spawn）
  - `packages/plugin` 的 TUI 宿主部分
  - `packages/ui` 的 8 个音频文件
- 直连宿主（`direct.ts` 直连运输层 + attach 直连分支）**留库并通用化**：第二个项目接自己语言的 NDJSON 直连后端时，只需实现线协议、改 spawn 配置。
- 品牌中性化：`brand.ts` 去掉 SudoDebugger 及 Python 引用注释，换中性默认名；`scriptName("trace32-tui")` 与 `show()` 的 "trace32-tui " 前缀 gate 一并中性化（默认中性名，启动器注入）。
- 产品特定行为显式裁决（2026-12-08 用户确认）：
  - **StartupStatus 状态横幅（`routes/home.tsx`，读 `T32_TUI_STATUS` / `~/.trace32-agent/tui_status.json`）→ 通用化保留**：环境变量改中性名（如 `TUI_STATUS`），文档化为库自带可选能力；删除其注释中的参考项目引用。
  - **virtual t32 模型（`component/dialog-model.tsx`）→ 保留**：库对直连协议的保护契约（后端 emit 虚拟 t32 provider 常量，UI 必须可展示）。
  - **单文件二进制 → 不再需要**：`build.sh`/`T32_TUI_BIN` 仅在文档中叙事（本仓从未实现），CLAUDE.md 改为文档化废弃。
- 主仓迁移为依赖引用：移除 `tui/upstream`，改 git 依赖（pin tag），启动器/文档同步更新，`e2e_m3` 整链回归全绿。
- 升级手册：README 记录上游基线（opencode v1.19.5）与未来升级 diff 流程（fork 维护手册）。

**非目标**
- 不发布 npm 包（git 仓库 + tag 即可满足多项目复用）。
- 不重写 UI 组件、不换渲染栈（保留 opentui/solid）。
- 不改 NDJSON 线协议字节（直连契约两端逐字节兼容是硬约束，见主仓 CLAUDE.md「直连协议契约」）。

**反目标**
- 不破坏主仓前后端契约与现有 e2e。
- 不留参考项目（Python 版）/ 上游符号的引用残留（已有清理规则适用，本次 brand.ts/attach.ts/home.tsx 残留一并清除）。
- 不让 vendor 迁移引入运行时行为变化（除品牌文案替换与 §4 明确的裁剪编辑）。

## 3. 约束（实测事实，写入文档作为规划依据）

- TUI 对内部包的 import 面（`packages/tui/src` 全量 grep 实证）：`@opencode-ai/sdk/v2`×27、`@opencode-ai/plugin/tui`×20、`@opencode-ai/core` 6 个子路径（共约 573 行，import 全是 node 内建 + effect/glob/minimatch/open 等纯第三方，**不触碰 provider/llm/session/agent**）、`@opencode-ai/ui` 音频×8。
- `packages/opencode/src/cli/tui/` 的 import：core（app-node-builder/global）、sdk/v2、tui。
- `packages/opencode/src/index.ts` **静态 import 全部 cmd**（yargs 装配），裁剪后入口必须保留最小 cmd 集合并验证 import 树完整（用 bun build 分析器查缺失）。
- `opencode` 包有 bin 入口：`{"opencode": "./bin/opencode"}`（bin/opencode 为可执行脚本，供依赖方启动）。
- 根 `package.json`：workspaces（14 包）+ catalog 钉死 `@opentui/*=0.4.5`、`packageManager: bun@1.4.4`；`bunfig.toml` 配 Solid JSX 插件（bun 直跑 TSX）。
- `node_modules` 已装（1.0G，被 gitignore）；提交内容 9.8MiB。
- 主仓对 `tui/upstream` 的引用面：`src/main.rs`（启动命令 `bun src/index.ts attach http://t32.direct`）、`README.md`、`CLAUDE.md`、两份 milestone docs。
- 主仓 `T32_DIRECT_BACKEND`/`T32_BACKEND_BIN` 等环境变量由启动器注入（direct.ts 消费）；`TuiConfig` 无 brand 字段（品牌是编译期常量，无运行时配置位）。

## 4. 方案权衡（对话已定，记录取舍）

| 方案 | 取舍 | 结论 |
|---|---|---|
| 档 A：同仓瘦身 | 保留 vendored 结构删除无用包；升级仍可 diff | 不满足「第二个项目复用」——仍嵌在本仓 |
| **档 B：独立仓库**（选） | 独立演进、tag 版本化、多项目 git 依赖引用；代价是上游升级变手工合并 | **采用**。用户明确复用意图 |
| 档 C：单文件 bundle | 解决部署不解决「独立库」 | 缓做（主仓 build.sh 缺失问题另行处理） |

形态子取舍（已在对话拍板）：
- **直连宿主留库**（第二项目只需实现 NDJSON 线协议 + 改 spawn 配置；库的边界=UI 壳+直连运输层）。
- **仓库名 `agent-tui`**（用户定）。
- 内部包名**保留 `@opencode-ai/*` 不变**（几百处 import 的改名面 > 语义收益）；README 声明 fork 来源。

评审（builder check）裁决——裁剪策略分叉（2026-12-08）：
- **允许对保留文件做行为保持的最小编辑**（砍 attach 非直连 HTTP 分支断掉 `@/server/auth`、trim `config/tui.ts` 到直连需要），core 维持 ~6 叶子。理由：只删不改会让宿主闭包拖入 server/auth、session/schema、plugin 宿主全链——独立库初衷落空；独立库即 fork 维护，「原样」修正为「行为不变、为裁剪可最小编辑」，升级手册相应记录 diff 面。
- `worker.ts`：随非直连 `tui` 命令一起删（其唯一 import 方 cli/cmd/tui.ts 不在保留集）。
- 上游基线 diff 面=保留文件被编辑的清单（升级手册要逐文件对照）。

## 5. 实施结构（交给 builder/plan 的骨架）

**A. 建新仓库 `agent-tui`（public）**
- 根：`package.json`（workspaces 收敛到 6 包 + catalog 原样）、`bunfig.toml`、`bun.lock`、`tsconfig.json`、`LICENSE`（MIT，opencode 原）、`README.md`（fork 声明 + 上游升级手册 + 直连协议指针）、`.gitignore`。
- `packages/tui`：行为保持搬入（含 test 子集、theme 33 JSON、keybind 等，不裁剪内部）；允许的最小编辑：品牌/scriptName 中性化、StartupStatus 通用化（`T32_TUI_STATUS`→`TUI_STATUS`）、参考残留注释清理（home.tsx 的 preflight 引用、brand.ts 等）。
- `packages/opencode`：裁剪到直连宿主——`src/index.ts`（命令集缩减：attach/direct 相关 + 最小集）+ `src/cli/tui/`（direct/layer/validate-session/worker？按 import 树定）+ `src/config/tui.ts` + bin；**删** server/llm/provider/acp/desktop 等。用 `bun build` 分析器迭代验证 import 树。
- `packages/core`：只留 6 个叶子模块 + 它们的传递依赖（effect 等第三方进 package.json）。
- `packages/sdk/js`：只留 v2 gen（client + types）。
- `packages/plugin`：只留 tui 宿主（`plugin/tui` 导出面）。
- `packages/ui`：只留 8 个音频文件 + 最小导出。
- 品牌：`brand.ts` → 中性默认名（如 `AgentTUI` 0.1.0）+ 注释注明「fork 自 opencode v1.19.5，品牌随仓配置」；清理 attach.ts 的 Python 注释残留。

**B. 直连层通用化**
- 保留 `T32_*` 环境变量名不变（协议层变量，文档注明语义），`T32_BACKEND_BIN` 已是可配置 spawn 目标——复用方能直接换。
- 直连协议契约（hello/event/rest/rest_reply/quit 帧、超时、stdout 保护）以主仓 CLAUDE.md「直连协议契约」为唯一事实来源，README 链过去。

**C. 主仓（lauterbach-trace32-agent）迁移**
- 删 `tui/upstream/`；根 `package.json` 以 bun git 依赖引入（如 `"opencode": "github:imind-lab/agent-tui#v0.1.0"`，bun 支持 git deps；具体语法实施时验证）——**遗留问题见「待定」**。
- `src/main.rs` 启动命令适配（工作目录/入口从 `tui/upstream/packages/opencode` 变为 node_modules 解析路径）。
- 更新 `README.md`/`CLAUDE.md`/两份 milestone docs（引用面已枚举）。
- `T32_TUI_BIN`/`build.sh`：**文档化废弃**（2026-12-08 用户确认不再需要单文件二进制；本仓从未实现，CLAUDE.md 同步修正）。

**D. 验收**
- agent-tui 独立冒烟：`bun install` 后 `--version` 输出中性品牌；TUI test 集通过；直连链路用一个**最小 stub NDJSON 后端**（放 agent-tui 的 examples/，实现 hello/event/rest/quit 最小面）驱动 `attach` 全链跑通。
- 主仓回归：`cargo test` 全绿（含 `e2e_m3`）+ TUI 冒烟 + 提交门槛三件套。
- 参考项目/上游符号残留扫描清零（复用既有 grep 清单）。

## 6. 待定（需要 builder 规划前落实或标记）

- 主仓依赖引用方式：bun git dependency（`github:` spec）对 workspace 包 + bin 入口的解析行为需实测；备选：git submodule 或 file: 指向本地 clone。**倾向 git 依赖，实施计划首步做 spike 验证**。
- `worker.ts`：随非直连 `tui` 命令删除（已决，评审复核）。
- `validate-session.ts`：随 attach 非直连 HTTP 分支删除（它在直连分支不被调用，且拖入 `@/session/schema`）。
- `src/main.rs:26-45` 目前硬编码 `tui/upstream` 路径与引导文案——迁移时需改为 node_modules 解析等价物（spike 一并验证）。

## 7. 风险与缓解

| 风险 | 缓解 |
|---|---|
| 裁剪后 import 树断裂（私有子路径） | bun build 分析器迭代 + 冒烟在裁剪每一步后跑 |
| 上游升级变手工合并 | README 升级手册 + 每次升级记录 diff 面 |
| 主仓启动路径迁移破坏 e2e | 迁移与回归同一步；e2e_m3 是现成回归网 |
| git 依赖拉取慢/鉴权 | public 仓库 + tag pin；备选 submodule |
| 品牌中性化影响用户界面认知 | 品牌仅供启动器注入；默认名+文档说明 |