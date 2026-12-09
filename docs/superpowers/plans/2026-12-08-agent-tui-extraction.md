# 提取独立 TUI 库（agent-tui）实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: 使用 superpowers:subagent-driven-development（推荐）或 superpowers:executing-plans 逐任务实现。步骤用 checkbox（`- [ ]`）跟踪。

**Goal:** 把 vendored opencode 的 TUI 运行路径提取为独立仓库 `imind-lab/agent-tui`（public，6 包裁剪版），主仓改为 git 依赖引用，双端验收全绿。

**Architecture:** 两个仓库协同。agent-tui = 纯 TUI 壳 + 直连宿主（NDJSON 直连运输层），品牌中性化，直连协议为对外保护契约；主仓（lauterbach-trace32-agent）删 `tui/upstream`，以 bun git 依赖（pin tag v0.1.0）消费 opencode 入口，Rust 启动器指向 node_modules 解析路径。

**Tech Stack:** bun 1.4.4（运行时）、Solid/opentui（渲染，不动）、TypeScript（裁剪编辑）、Rust（主仓启动器小改）、yargs（CLI 装配）。

**Spec:** [docs/superpowers/specs/2026-12-08-agent-tui-extraction-design.md](../specs/2026-12-08-agent-tui-extraction-design.md)

## Global Constraints

- 包名保留 `@opencode-ai/*` 不变；`packageManager: bun@1.4.4`；catalog 钉死 `@opentui/*=0.4.5`。
- NDJSON 线协议字节保持不变（hello/event/rest/rest_reply/quit；hello 15s / rest 30s 超时）；`T32_*` 环境变量名保留（库内为协议层变量）。
- 品牌/scriptName/残留注释中性化：无 SudoDebugger、无参考项目（Python 版）与上游符号引用（含 attach.ts「spawn Python」、home.tsx「bridge/preflight.py」注释）。
- 提交签名：无 Co-Authored-By、无 AI 生成声明。
- 推送（agent-tui 建仓 push、主仓 push）必须经用户确认后执行。
- 两个仓库各自的提交门槛：agent-tui = `bun test` 全绿 + 冒烟；主仓 = `cargo test` + `cargo clippy --all-targets -- -D warnings` + `cargo fmt --check`。

## Review Focus

- **scriptName 中性化与 `show()` gate 不一致**：改 `scriptName("trace32-tui")` 忘改 `text.startsWith("trace32-tui ")` gate → 首次输出被吞/双前缀。Task 4 加单测钉死两者同源。
- **StartupStatus 改名后成为无人知道的孤儿能力**：`T32_TUI_STATUS`→`TUI_STATUS` 后主仓不再引用，两仓需各留一处文字引用（README/代码注释）钉住新名。Task 3 加 grep 断言。
- **plugin host stub 后 builtin 侧栏分区消失**：直连分支把插件宿主替换为 no-op 后，`feature-plugins/sidebar/`（files/mcp/lsp/todo/footer）是 TUI 内置，不依赖宿主；Task 4 冒烟断言进程存活且 stderr 无宿主相关报错。
- **主仓启动器引导文案指向已删路径**：`src/main.rs:29-30` 引导文案提及 `tui/upstream/`，迁移后必须同步改写，否则用户在无依赖时得到误导。Task 8 更新并断言文案不再出现该路径。
- **直连协议承载面收窄后行为漂移**：agent-tui 的 stub 验证只覆盖最小路由，坏帧忽略/单帧异常回 500 是主仓 e2e_m3 的既有断言——Task 6 的协议测试**必须**包含坏帧与 500 两个用例，防止裁剪顺手改坏帧循环。

---

### Task 1: 建 agent-tui 仓库骨架（本地，不推送）

**Files:**
- Create: `/tmp/agent-tui/` 整仓（`gh repo create` 后本地初始化到工作区外的路径——本任务在**新仓库目录**操作，不在主仓）

**Interfaces:**
- Produces: 目录布局（后续任务全部依赖）——`packages/{tui,opencode,core,plugin,sdk/js,ui}` + 根 `package.json`（workspaces 6 包 + catalog 原样拷自 `tui/upstream/package.json`）+ `bunfig.toml` + `tsconfig.json` + `LICENSE`(MIT) + `.gitignore` + `README.md` 骨架。

- [ ] **Step 1: 建仓与初始化**

```bash
gh repo create imind-lab/agent-tui --public --confirm
gh repo clone imind-lab/agent-tui /tmp/agent-tui 2>/dev/null || git clone https://github.com/imind-lab/agent-tui.git /tmp/agent-tui
cd /tmp/agent-tui && git config user.name daniel && git config user.email ant8090@gmail.com
```

（clone 走 github.com 需本机 hosts 绕行 + HTTP/1.1；失败则先创建本地目录 `mkdir -p /tmp/agent-tui && git init`，推送留到 Task 7 一起处理。）

- [ ] **Step 2: 复制根配置文件（排除 node_modules/.turbo/dist）**

```bash
rsync -a --exclude node_modules --exclude .turbo --exclude dist \
  /Users/daniel/Desktop/workspace/imind-ai/lauterbach-trace32-agent/tui/upstream/package.json \
  /Users/daniel/Desktop/workspace/imind-ai/lauterbach-trace32-agent/tui/upstream/bunfig.toml \
  /Users/daniel/Desktop/workspace/imind-ai/lauterbach-trace32-agent/tui/upstream/tsconfig.json \
  /tmp/agent-tui/
```

- [ ] **Step 3: 根 package.json 收敛到 6 包 + LICENSE + .gitignore**

`workspaces.packages` 改为 `["packages/*", "packages/sdk/js"]`（**保留 sdk/js 子路径形式**——sdk 的 exports 依赖它），先拷全部 14 包目录再逐个删（删包在 Task 4/5，本任务先拷全量 14 包，保证根配置可解析）。`LICENSE` 拷主仓 `LICENSE`（Apache-2.0 不适用——opencode 是 MIT，用 `tui/upstream/LICENSE`）。

- [ ] **Step 4: 验证骨架**

Run: `cd /tmp/agent-tui && bun install && bun --cwd packages/opencode src/index.ts --version`
Expected: 输出 `local`（现状即此，验证链路通）或版本号。

- [ ] **Step 5: Commit（不推送）**

```bash
git add -A && git commit -m "chore: agent-tui skeleton (vendored opencode v1.19.5 full tree)"
```

---

### Task 2: packages/tui 中性化编辑

**Files:**
- Modify: `packages/tui/src/brand.ts`、`packages/tui/src/routes/home.tsx`、`packages/tui/src/util/presentation.ts`、`packages/tui/src/component/dialog-model.tsx`（保留不动，仅确认）

**Interfaces:**
- Produces: `BRAND_NAME = "AgentTUI"` / `BRAND_VERSION = "0.1.0"`（brand.ts）；StartupStatus 环境变量 `TUI_STATUS`（home.tsx）；presentation.ts 中立文案。
- Consumes: Task 1 布局。

- [ ] **Step 1: brand.ts 中性化**

`packages/tui/src/brand.ts`：`BRAND_NAME` 改 `"AgentTUI"`；删除注释中的参考项目/Python 引用，改为「fork 自 opencode v1.19.5，品牌可随仓改」。

- [ ] **Step 2: home.tsx StartupStatus 通用化**

`packages/tui/src/routes/home.tsx`：环境变量 `T32_TUI_STATUS` → `TUI_STATUS`；默认路径 `~/.trace32-agent/tui_status.json` → `~/.agent-tui/tui_status.json`；删除注释中「Python 侧（bridge/preflight.py）」引用（残留清理）；行为不变。

- [ ] **Step 3: presentation.ts 文案中立化**

`packages/tui/src/util/presentation.ts`：硬编码 `"trace32-agent -s <id>"` 提示改为中性文案（如 `"agent -s <id>"`），不引产品名。

- [ ] **Step 4: 验证 + 改名钉死**

Run: `cd /tmp/agent-tui && bun test packages/tui 2>&1 | tail -3`
Expected: 全绿（TUI 自带测试集）。

Run: `cd /tmp/agent-tui && grep -rn "SudoDebugger\|T32_TUI_STATUS\|trace32-agent\|bridge/preflight" packages/tui/src | grep -v node_modules | wc -l`
Expected: `0`。

- [ ] **Step 5: Commit**

```bash
git add -A && git commit -m "chore(tui): neutralize branding, generalize TUI_STATUS, strip residue comments"
```

---

### Task 3: packages/opencode 直连宿主裁剪

**Files:**
- Create: `packages/opencode/src/index.ts`（裁剪版入口）、删除 `src/cli/cmd/*` 中非保留命令、`src/server/`、`src/plugin/`（宿主断链）、`src/provider/` 等
- Modify: `packages/opencode/src/cli/tui/direct.ts`（不动逻辑，仅确认 spawn 行）、`packages/opencode/src/cli/cmd/attach.ts`（砍非直连分支）、`packages/opencode/src/cli/tui/validate-session.ts`（删）

**Interfaces:**
- Produces: `scriptName` 中性常量（如 `"agent-tui"`）+ `show()` gate 同源；`createDirectTransport()` 签名不变（Task 6 直接用）；plugin host 替换 no-op 后 `run()` 签名不变。
- Consumes: Task 2 品牌常量。

- [ ] **Step 1: 裁剪入口 index.ts**

`packages/opencode/src/index.ts`：命令集收敛为 yargs 最小装配（`attach` + `version` + `help` + `completion`），静态 import 只留 `AttachCommand` 与必要模块；`scriptName` 改 `"agent-tui"`；**同步改 `show()` gate 的前缀判断与 scriptName 同常量**（Review Focus：两个字符串必须同源，用单一常量导出）。删除 `server/`、`plugin/`、`provider/`、`account/`、`auth/`、`mcp/`、`session/`（保证 import 树完整由 Steps 3-4 收敛）。

- [ ] **Step 2: attach.ts 砍非直连分支**

`packages/opencode/src/cli/cmd/attach.ts`：删 `T32_DIRECT_BACKEND !== "1"` 之后的 HTTP/mini/replay 分支代码，删 `ServerAuth` import（断掉 `@/server/auth`）；直连分支保留原样（含动态 import `../tui/direct`、`@/config/tui`、`../tui/layer`）。删 `validate-session.ts`（其唯一调用方在已删分支）。

- [ ] **Step 3: plugin host no-op 替换**

`packages/opencode/src/cli/cmd/attach.ts` 直连分支：`createLegacyTuiPluginHost()` 替换为最小 stub——签名不变、实现返回空宿主（不动态 import `@/plugin/tui/runtime`；Review Focus：ui 内置 feature-plugins 不依赖它）。删除 `src/plugin/` 目录。

- [ ] **Step 4: import 树验证（迭代到零缺失）**

Run: `cd /tmp/agent-tui/packages/opencode && bun build --target bun src/index.ts --outfile /tmp/agent-tui-build.js`
Expected: 成功无 `Could not resolve`（bun build 分析器会把缺失 import 全部列出；逐项决定「补回最小文件」或「删引用」，迭代至成功）。

- [ ] **Step 5: 冒烟 + scriptName 门控测试**

新增 `packages/opencode/src/index.test.ts`：
- 断言 `scriptName` 常量与 `show()` gate 前缀相等（防双前缀），
- `--version` 输出不再含 `trace32`。

Run: `cd /tmp/agent-tui && bun test packages/opencode`

Run: `cd /tmp/agent-tui/packages/opencode && bun src/index.ts --version`
Expected: 输出 `local` 或 `AgentTUI …`，退出码 0，不带 `trace32-tui` 前缀。

- [ ] **Step 6: Commit**

```bash
git add -A && git commit -m "feat(opencode-host): trim to direct host, neutral scriptName, no-op plugin host"
```

---

### Task 4: core/sdk/plugin/ui 裁剪收敛

**Files:**
- Delete: `packages/core/src` 中非保留子模块、`packages/sdk/js/src/gen`（v1）、`packages/plugin/src` 非 tui 面、`packages/ui/src` 非音频
- Modify: 各包 `package.json`（exports/依赖收敛）、根 `package.json`（workspaces 删多余包）

**Interfaces:**
- Produces: core 保留集 = 7 叶子 + 宿主闭包必需项（`{open, installation/version, flag, global, util/glob, util/flock}` + 按 import 树追加的最小集，**不得**包含 provider/llm/session/agent 逻辑）。
- Consumes: Task 3 的 import 树结论（bun build 输出作为保留集的唯一依据）。

- [ ] **Step 1: 按 Task 3 build 输出收敛 core**

把 `bun build` 报告的 `@opencode-ai/core/*` 引用路径做成保留清单；`packages/core/src` 只留清单内文件及其传递依赖（第三方如 effect/glob 进 `package.json` dependencies）。

- [ ] **Step 2: 删除 8 个多余包 + 根 workspaces 收敛**

`packages/{server,llm,codemode,desktop,app,console,http-recorder,script}`（根目录若存在）删除；`workspaces.packages` 收敛为 `["packages/tui","packages/opencode","packages/core","packages/plugin","packages/sdk/js","packages/ui"]`。

- [ ] **Step 3: 全新安装验证**

```bash
cd /tmp/agent-tui && rm -rf node_modules && bun install
```

Expected: 干净安装成功（无对已删包的解析失败）。

- [ ] **Step 4: 双冒烟**

Run: `cd /tmp/agent-tui/packages/opencode && bun src/index.ts --version`
Expected: 退出码 0。

Run: `cd /tmp/agent-tui && bun test`（全包测试）
Expected: 全绿。

- [ ] **Step 5: Commit**

```bash
git add -A && git commit -m "chore: prune to 6 packages, core leaf subset per import tree"
```

---

### Task 5: stub 直连后端 + 直连协议集成测试

**Files:**
- Create: `examples/stub-backend.ts`（最小 NDJSON 直连后端：stdin 逐行读，`hello`→`server.connected` 事件、`rest`→`rest_reply` 最小路由（`/session` 等 200 合法 v1 形状）、坏帧忽略、单帧异常回 500、`quit`/EOF 优雅退出）
- Test: `tests/direct-protocol.test.ts`

**Interfaces:**
- Produces: stub 后端线协议 = 主仓 CLAUDE.md「直连协议契约」的最小面（hello 帧 <`{"kind":"hello","version":"2"}`>、event 帧带 `payload{id,type,properties}`、rest_reply 带原样 id）。
- Consumes: `createDirectTransport()`（Task 3 保证签名不变）；`T32_DIRECT_BACKEND`/`T32_BACKEND_BIN` 环境变量。

- [ ] **Step 1: 写 stub-backend.ts（最小面）**

实现上述帧契约；`server.connected` 在 hello 后立即发；REST 最小路由返回 200 合法 v1 形状（`/config/providers`、`/session`），未知路由 404。

- [ ] **Step 2: 写失败测试（协议级，不启 TUI 全屏）**

`tests/direct-protocol.test.ts`（`bun test`）：
- `createDirectTransport()` 设 `T32_DIRECT_BACKEND=1`、`T32_BACKEND_BIN=examples/stub-backend.ts`，用 `transport.fetch` 走 REST、`transport.events` 收事件；
- 断言：hello 后就绪、`rest`→`rest_reply` 的 id 原样带回、未知路由 404、**坏帧不杀后端**（stub 收到烂行后仍响应下一帧）、**单帧异常回 500**（stub 对特定位抛错）、`cleanup()` 后 `quit` 优雅退出（stderr 有退出标记）。
- 先运行确认失败（stub 未实现）。

- [ ] **Step 3: 实现 stub 至测试全绿**

Run: `cd /tmp/agent-tui && bun test tests/direct-protocol.test.ts`
Expected: PASS（全部断言）。

- [ ] **Step 4: Commit**

```bash
git add -A && git commit -m "test(direct): stub NDJSON backend, protocol-level transport tests"
```

---

### Task 6: agent-tui 全量回归、文档定稿、版本化推送

**Files:**
- Create: `README.md`（fork 声明 + 上游升级手册 + 直连协议指针 + 环境变量表）
- Modify: `LICENSE` 确认（MIT，opencode 原）

**Interfaces:**
- Produces: `tag v0.1.0`（Task 7 的 git 依赖 spec 消费）；README 记录 `T32_*` 为协议层变量（T32_DIRECT_BACKEND/T32_BACKEND_BIN/T32_DIRECT_CWD/TRACE32_LOG_DIR/T32_DIRECT_STATE/T32_TUI_STATUS 已改名 TUI_STATUS 的说明）。

- [ ] **Step 1: README 定稿**

fork 声明（opencode v1.19.5，MIT，内部包名保留 `@opencode-ai/*`）；升级手册（基线 diff 面 = 本计划 Task 2/3 编辑清单：brand.ts、home.tsx、presentation.ts、index.ts、attach.ts、validate-session 删除、plugin host stub——升级时逐文件对照）；直连协议指针（主仓 CLAUDE.md「直连协议契约」为唯一事实来源）+ 环境变量表（`T32_*` 协议层变量 + `TUI_STATUS`）。

- [ ] **Step 2: 残留扫描清零**

Run: `cd /tmp/agent-tui && grep -rnE "SudoDebugger|trace32-agent|vector-ai|prompt_runner|parts\.py|bridge/preflight|spawn Python|Python 原|参考实现|上游符号" --include="*.rs" --include="*.ts" --include="*.tsx" --include="*.md" --include="*.json" packages/ README.md LICENSE 2>/dev/null | grep -v node_modules | wc -l`
Expected: `0`（README/CHANGELOG 中**有意**的协议文档引用除外，需人工核对清单）。

- [ ] **Step 3: 全量回归**

Run: `cd /tmp/agent-tui && rm -rf node_modules && bun install && bun test && bun --cwd packages/opencode src/index.ts --version`
Expected: 全部 PASS + 退出码 0。

- [ ] **Step 4: 提交 + tag + 推送（推送需用户确认）**

```bash
git add -A && git commit -m "docs: fork declaration, upgrade handbook, protocol pointers (v0.1.0)"
git tag v0.1.0
# 推送前向用户确认：
git push origin main --tags
```

Expected: GitHub 仓库 `imind-lab/agent-tui` main + tag `v0.1.0`。（网络绕行：hosts + HTTP/1.1 + 探测循环，复用 repo-uploaded 记忆。）

---

### Task 7: 主仓迁移到 git 依赖

**Files:**
- Modify: `/Users/daniel/Desktop/workspace/imind-ai/lauterbach-trace32-agent/package.json`（新增依赖）、`src/main.rs`、`README.md`、`CLAUDE.md`、`docs/specs/2026-12-06-milestone1-direct-backend.md`、`docs/superpowers/plans/2026-12-06-milestone1-direct-backend.md`
- Delete: `tui/upstream/`（git rm -r）

**Interfaces:**
- Consumes: `imind-lab/agent-tui#v0.1.0`（Task 6）；`opencode` 包 bin/入口 `node_modules/opencode/src/index.ts`。

- [ ] **Step 1: git 依赖机制验证（spike，先于任何改动）**

```bash
cd /Users/daniel/Desktop/workspace/imind-ai/lauterbach-trace32-agent
# package.json 加 devDependency: {"opencode": "github:imind-lab/agent-tui#v0.1.0"}
bun install
bun node_modules/opencode/src/index.ts --version
```

Expected: 退出码 0。失败则记 fallback：`"opencode": "file:/tmp/agent-tui"`（本地路径依赖，README 注明 CI/换机需先 clone），两种方案二选一写入本次 commit message 与 CLAUDE.md。

- [ ] **Step 2: 删 tui/upstream + 根 package.json 收敛**

`git rm -r tui/upstream`；根 `workspaces.packages` 删除 tui 相关 workspace 段（或整段 workpaces 改为仅依赖）。

- [ ] **Step 3: main.rs 解析路径改造**

`src/main.rs:38-39`：`opencode_dir` 改 `cwd.join("node_modules/opencode")`，`tui_root` 改根 `node_modules`；`src/main.rs:29-30` 引导文案更新（提示先 `bun install` 装 agent-tui，路径不再提 `tui/upstream/`，并删 `T32_TUI_BIN` 相关文档化废弃说明——或保留注释注明「单文件二进制已废弃」）。

- [ ] **Step 4: 文档同步 + 启动器冒烟**

`README.md`/`CLAUDE.md`/两份 milestone docs：`tui/upstream/` 引用全部改为 agent-tui 依赖说明（引用面已枚举于设计 §3）。

Run: `cd /Users/daniel/Desktop/workspace/imind-ai/lauterbach-trace32-agent/node_modules/opencode && T32_DIRECT_BACKEND=1 bun src/index.ts attach http://t32.direct`（3 秒后 ctrl-c）
Expected: TUI 渲染启动、无 `module not found`、stderr 无宿主报错。

Run: `cd /Users/daniel/Desktop/workspace/imind-ai/lauterbach-trace32-agent && cargo build`
Expected: 编译成功。

- [ ] **Step 5: 回归 + Commit + 门禁**

Run: `cargo test && cargo clippy --all-targets -- -D warnings && cargo fmt --check`
Expected: 全绿（含 `e2e_m3`——它 spawn 后端二进制，不依赖 TUI 路径；若 e2e 有引用 `tui/upstream` 的用例，属 Step 4 文档面，加到 Step 4 一起改）。

```bash
git add -A && git commit -m "refactor(tui): consume agent-tui via git dependency, drop vendored upstream tree"
```

---

### Task 8: 全量验收

**Files:**
- 无代码改动；验收性检查

- [ ] **Step 1: 双仓残留扫描**

Run（两个仓库各一次）：grep 清单同 Task 6 Step 2 + `Co-Authored-By` 计数。

- [ ] **Step 2: 主仓门槛三件套**

Run: `cargo test && cargo clippy --all-targets -- -D warnings && cargo fmt --check`
Expected: 全绿。

- [ ] **Step 3: 端到端整链**

Run: `cd /Users/daniel/Desktop/workspace/imind-ai/lauterbach-trace32-agent && T32_DIRECT_BACKEND=1 bun node_modules/opencode/src/index.ts attach http://t32.direct`（3 秒后 ctrl-c）
Expected: TUI 渲染启动、无 `module not found`；stderr 无宿主报错。

- [ ] **Step 4: 主仓 push（推送需用户确认）**

```bash
git push origin main
```

Expected: 远程 `imind-lab/lauterbach-trace32-agent` main 更新。

- [ ] **Step 5: 验收记录入账本**

`.superpowers/sdd/` 新建 `2026-12-08-agent-tui-extraction/progress.md`（gitignore，遵循 M3 账本惯例），记录双仓 commit/tag 区间与验收结果。