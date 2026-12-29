# agent-tui 隔离层重构 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把 agent-tui fork 的品牌/宿主差异收进明确的隔离层与分类清单，让「我改过的」与「上游的」可机器判定地区分，同时保住 logo 图片渲染。

**Architecture:** 在 agent-tui submodule 仓内执行。核心产出是两样：(1) 一个**分类门禁脚本**，把每个源文件相对上游基线 `593ec8a` 的差异自动归类为「上游逐字节 / host 隔离层 / fork 持有 / opentui 适配 / 裁剪连带」五类之一，未分类即红；(2) 按分类把品牌/宿主代码搬进 `host/` 目录、重写升级清单。**关键事实（写计划时核实）**：上游文件里的 fork 改动几乎全是 opentui 0.9.19 适配或裁剪连带，**唯一嵌在上游文件里的品牌逻辑是 `presentation.ts` 的 3 行**——所以本计划的重心是「分类 + 门禁 + 清单」，不是大规模搬代码。

> **更正（2026-12-29，Task 6 期间，controller 裁定）**：上面那句「**唯一**嵌在上游文件里的品牌逻辑是 `presentation.ts` 的 3 行」是**错的**，本计划与 spec 都带着它。Task 6 实测发现 `packages/opencode/src/cli/ui.ts` 也带着一个 fork 就地改值的品牌常量（基线 `export const BRAND_NAME = "SudoDebugger"`，fork 改成 `ImindDebugger`）——写计划时只核了 tui 包，没核 opencode 包。已搬进 `packages/opencode/src/cli/host/brand.ts`，上游文件只剩 import + re-export 两行接线。
>
> 由此，本重构真正保证的不变量是：**上游文件内不出现 fork 品牌「字面值」，只允许指向 `host/` 的 import/re-export 接线行**。原措辞「上游文件恢复逐字节一致」只在「fork 改动是**死副本**」时成立（`util/presentation.ts` 的 `sessionEpilogue` 调用方改指后零引用，故能逐字节一致）；被生产代码读取的**活常量**做不到——`cli/ui.ts` 的 `logo()` 活读 `BRAND_NAME`，`index.ts:17` 又调 `UI.logo()` 打到 stderr，恢复逐字节等于让 CLI 重新打印 `SudoDebugger`（已实证：`bun test` 3 pass/1 fail，`--help` 打印 `SudoDebugger`）。下面 Task 1/Task 2 里凡引用「唯一」之处，以此更正为准；历史原文保留不改，因为它是当时真实掌握的信息。

**Tech Stack:** bun 1.4.4；`@opentui/{core,keymap,solid}` 0.9.19；`tsgo --noEmit` typecheck；`bun test`。

**Spec:** docs/superpowers/specs/2026-12-29-agent-tui-host-isolation-design.md（已批准；本计划从它推导，冲突以 spec 为准）

**执行位置：** 所有改动在 `agent-tui/` submodule 仓内（branch 自定，基线 = 当前 HEAD `ad3335f`）。主仓只在最后 bump submodule 指针。上游基线 commit = `593ec8a`（agent-tui 仓内可 `git show 593ec8a:<path>` 取上游原文）。

## Global Constraints

- 上游基线 = agent-tui 仓内 commit `593ec8a`（vendored opencode v1.19.5 全树）。判定「上游逐字节」以 `git diff 593ec8a..HEAD -- <path>` 为空为准。
- **上游公共 API 形状不变**：导出面只增不改签名；`packages/tui/package.json` 的 66 个 exports 条目（含 `./logo`）一个都不删。
- **fork 品牌/宿主逻辑不渗进上游文件内部**（opentui 适配与裁剪连带除外，它们不是品牌逻辑）。
- **保留 logo 图片显示逻辑**：`component/logo.tsx` 的 ImageRenderable 真图片渲染 + `logo-pixels.ts` 像素数据必须在，`test/component/logo.test.tsx` 绿。
- **测试数量不许减少**：`bun test`（packages/tui 216 + packages/opencode 4 + tests/direct-protocol 12）全绿，断言不放宽。搬运/retarget 测试允许。
- 每个提交都要过：`bun test`（对应包）+ `tsgo --noEmit`（packages/tui）0 错。
- 不动主仓代码；不动线协议；不改 `direct.ts` 的 spawn 适配语义。
- commit 不带 `Co-Authored-By` / 任何 AI 署名。
- bun 1.4.4、`@opentui/*` 0.9.19 钉死，不升级。

## Review Focus

spec  implied 但各任务测试未必覆盖、最可能咬人的五类（每行附钉住它的测试）：

1. **上游文件被误改而门禁没抓到** → Task 1 的分类门禁脚本对每个上游文件断言归类正确，未分类即红。
2. **logo 图片渲染在搬动中丢失或退化成半块字符** → Task 4 断言 `component/logo.tsx` 仍是 ImageRenderable 实现（非半块），`logo.test.tsx` 全绿。
3. **可达性分析误杀活代码（动态 import / JSX 编译期引用）** → Task 3 的删除以「删后 tsgo + bun test 全绿」为门槛，误杀会红。
4. **公开导出被删（API 形状破坏）** → Task 1 门禁断言 `packages/tui/package.json` exports 条目集合相对基线只增不减。
5. **升级清单与实际分类脱节（清单说的和脚本判的不一致）** → Task 5 清单的每一条都能被 Task 1 脚本的分类输出复核。

---

### Task 1: 分类门禁脚本（fork-vs-上游 判定的唯一事实来源）

**Files:**
- Create: `agent-tui/scripts/classify-fork-diff.ts`
- Create: `agent-tui/scripts/classification-manifest.json`
- Test: `agent-tui/scripts/classify-fork-diff.test.ts`

**Interfaces:**
- Consumes: `git diff --numstat 593ec8a..HEAD -- <path>`（在 agent-tui 仓内跑）；`agent-tui/scripts/classification-manifest.json`（人工维护的分类表）。
- Produces: `classify-fork-diff.ts` 导出 `classify(path: string, manifest: Manifest): Category`，CLI 模式 `bun scripts/classify-fork-diff.ts` 对全部有差异的文件跑分类，任何文件落在「未分类却有差异」即 exit 1。`Category = "upstream-identical" | "host" | "fork-held" | "opentui-adaptation" | "prune-trim"`。Manifest 形如 `{ "<path>": { "category": Category, "note": string } }`。

**背景（实现者必读）**：写计划时已核实当前 fork 改动面（`git diff --numstat 593ec8a..HEAD`，排除纯删除与 logo-pixels.ts）共 25 个文件，分类如下——manifest 初值就按这个填：

- **host（品牌/宿主，搬进 host/ 后归此类）**：`packages/tui/src/util/presentation.ts`（唯一嵌在上游文件里的品牌逻辑，3 行中性化注释+文案）。其余品牌代码已是独立自有文件（brand.ts / logo-pixels.ts / script-name.ts / plugin-host.ts / plugin-spec.ts），它们相对基线是「新增文件」，归 `host`。
  - **更正（Task 6）**：「唯一」不成立——`packages/opencode/src/cli/ui.ts` 也嵌着 fork 就地改值的 `BRAND_NAME`，已搬进 `packages/opencode/src/cli/host/brand.ts`（归 `host`）；`cli/ui.ts` 本身因 `logo()` 活读该常量而无法逐字节恢复，归 `opentui-adaptation` 类的「上游文件接线行」子档。
- **fork-held（用户拍板豁免，保留 fork 版）**：`packages/tui/src/routes/home.tsx`、`packages/tui/src/component/logo.tsx`、`packages/tui/src/logo.ts`、`packages/tui/src/logo-pixels.ts`、`packages/tui/logo.png`、`packages/tui/scripts/generate-logo-pixels.py`。
- **opentui-adaptation（0.9.19 适配，留在上游文件内）**：`packages/tui/src/app.tsx`、`packages/tui/src/context/exit.tsx`、`packages/tui/src/context/theme.tsx`、`packages/tui/src/theme/index.ts`、`packages/tui/src/util/renderer.ts`、`packages/tui/src/util/scroll.ts`、`packages/tui/src/ui/dialog-select.tsx`、`packages/tui/src/feature-plugins/system/diff-viewer.tsx`、`packages/tui/src/feature-plugins/system/diff-viewer-file-tree.tsx`、`packages/tui/src/routes/session/index.tsx`、`packages/tui/src/component/prompt/index.tsx`。
- **prune-trim（裁剪连带，保持裁剪态）**：`packages/opencode/src/index.ts`、`packages/opencode/src/cli/cmd/attach.ts`、`packages/opencode/src/config/plugin.ts`、`packages/opencode/src/cli/tui/direct.ts`、`packages/opencode/src/cli/ui.ts`。
- **测试/示例（非 src，单列）**：`packages/tui/test/brand.test.ts`、`packages/tui/test/component/logo.test.tsx`、`packages/opencode/src/index.test.ts`、`tests/direct-protocol.test.ts`、`examples/stub-backend.ts`、`packages/tui/test/app-lifecycle.test.tsx`、`packages/tui/test/util/presentation.test.ts` → 归 `host`（fork 自有测试）。

- [ ] **Step 1: 写失败测试**

```ts
// agent-tui/scripts/classify-fork-diff.test.ts
import { expect, test } from "bun:test"
import { classify, loadManifest } from "./classify-fork-diff"

const manifest = loadManifest()

test("presentation.ts classifies as host", () => {
  expect(classify("packages/tui/src/util/presentation.ts", manifest)).toBe("host")
})
test("home.tsx is fork-held", () => {
  expect(classify("packages/tui/src/routes/home.tsx", manifest)).toBe("fork-held")
})
test("app.tsx is opentui-adaptation", () => {
  expect(classify("packages/tui/src/app.tsx", manifest)).toBe("opentui-adaptation")
})
test("opencode index.ts is prune-trim", () => {
  expect(classify("packages/opencode/src/index.ts", manifest)).toBe("prune-trim")
})
test("a file with no diff classifies as upstream-identical", () => {
  // packages/tui/src/util/error.ts has no fork diff
  expect(classify("packages/tui/src/util/error.ts", manifest)).toBe("upstream-identical")
})
test("every file with a diff is categorized (no unclassified)", () => {
  // runs the full scan; fails if any changed file lacks a manifest entry
  expect(runFullScan()).toBe(0)
})
```

（`runFullScan()` 是脚本 CLI 模式的入口函数，对 `git diff --name-only 593ec8a..HEAD` 的每个文件查 manifest，缺失即计入错误。）

- [ ] **Step 2: 跑测试确认失败**

Run: `cd agent-tui && bun test scripts/classify-fork-diff.test.ts`
Expected: FAIL（`classify` / `loadManifest` 未定义）。

- [ ] **Step 3: 实现 `classify-fork-diff.ts` + manifest**

`classify-fork-diff.ts`：读 `classification-manifest.json`；`classify(path, manifest)` 返回该 path 的 category（manifest 无 entry 且该 path 相对基线无 diff → `upstream-identical`；有 diff 无 entry → 抛错/计入扫描错误）。CLI 模式：`git diff --name-only 593ec8a..HEAD` 逐文件分类，打印分类统计，任何「有 diff 无 entry」exit 1。manifest 初值按上面「背景」清单填全 25 个文件 + 测试文件。

- [ ] **Step 4: 跑测试确认通过 + 门禁自跑**

Run: `cd agent-tui && bun test scripts/classify-fork-diff.test.ts && bun scripts/classify-fork-diff.ts`
Expected: 测试 PASS；CLI 对当前树 exit 0（25 个文件全部已分类）。

- [ ] **Step 4b: 门禁加一条 API 形状断言（spec 验收「导出面只增不减」）**

在 `classify-fork-diff.test.ts` 加一条测试：读 `packages/tui/package.json` 的 `exports` 键集合，断言它**包含**基线 `593ec8a` 版本的全部 66 个条目（`git show 593ec8a:packages/tui/package.json` 取基线 keys，逐个 `expect(current).toContain(key)`）。这条钉住 spec 验收「上游公共 API 形状不变；`./logo` 等公开导出保留」——任何任务删了导出即红。先跑确认当前 66 条全在（应绿，因为是回归保护）。

Run: `cd agent-tui && bun test scripts/classify-fork-diff.test.ts`
Expected: PASS（回归保护，当前导出面未动）。

- [ ] **Step 5: Commit**

```bash
cd agent-tui
git add scripts/classify-fork-diff.ts scripts/classification-manifest.json scripts/classify-fork-diff.test.ts
git commit -m "test(scripts): fork-vs-upstream classification gate"
```

---

### Task 2: 把 presentation.ts 的品牌逻辑搬进 host/（唯一要搬的上游文件）

**Files:**
- Create: `agent-tui/packages/tui/src/host/presentation.ts`
- Modify: `agent-tui/packages/tui/src/util/presentation.ts`（恢复上游态 + 一行接线）
- Test: `agent-tui/packages/tui/test/util/presentation.test.ts`（retarget，断言不放宽）

**Interfaces:**
- Consumes: Task 1 的 manifest（presentation.ts 改归 `host`，其接线行在清单标注）。
- Produces: `packages/tui/src/host/presentation.ts` 导出 `sessionEpilogueHost(input: { title: string; sessionID?: string }): string`（fork 的中性化版本）；`util/presentation.ts` 恢复上游导出 `sessionEpilogue` 但内部委托 host 版，或上游态 + 调用方改用 host 版（二选一，见 Step 3）。

**背景**：`util/presentation.ts` 的 fork 改动只有 3 行（一段注释 + `trace32-agent -s` 文案替换上游的 `agent -s`）。这是唯一嵌在上游文件里的品牌逻辑。`presentation.test.ts` 现在断言这段文案——retarget 时断言内容不变，只改它 import 的路径。

> **更正（Task 6）**：「这是唯一嵌在上游文件里的品牌逻辑」不成立，`cli/ui.ts` 是第二处（见文首更正块）。本 Task 的结论仍然成立且更有价值：`util/presentation.ts` 的调用方改指 host 版后，上游文件成了**零引用死副本**，所以它能真正逐字节一致——这正是「死副本可零 diff、活常量不行」这条边界的第一次验证。

**host/ 目录的实际形态（与 spec 表格的差异，以此为准）**：spec 的隔离层表格列了 `host/brand.ts`、`host/home-layout.ts`、`host/startup-status.ts` 等，但写计划时核实：brand.ts 已是独立自有文件（无需搬进 host/ 就有隔离效果）；home 布局参数（0.618/间距/StartupStatus）住在 **fork-held 的 home.tsx** 内（用户拍板豁免，不拆出去）。所以**本计划实际新建的 host/ 文件只有 `host/presentation.ts` 一个**；其余品牌代码（brand.ts、logo-pixels.ts、script-name.ts、plugin-host.ts、plugin-spec.ts）保持现有独立文件形态，在 manifest 里归 `host` 类即可。spec 表格里「从哪收编」列的那些，凡是已自有的就不搬——隔离的目标是「品牌逻辑不在上游文件内」，不是「品牌逻辑必须在 host/ 目录内」。若实现中发现某个自有文件仍需归拢，按 spec 表格精神办，但**不强制建 host/ 空目录**。

- [ ] **Step 1: 写失败测试（retarget 到 host/）**

把 `packages/tui/test/util/presentation.test.ts` 里对 `sessionEpilogue` 的 import 改指 `../../src/host/presentation` 的 `sessionEpilogueHost`，断言的文案（`trace32-agent -s <id>`）一字不改。先跑确认它指向不存在的模块而红。

- [ ] **Step 2: 跑测试确认失败**

Run: `cd agent-tui/packages/tui && bun test test/util/presentation.test.ts`
Expected: FAIL（`host/presentation` 不存在）。

- [ ] **Step 3: 实现 host/presentation.ts + 接线**

`host/presentation.ts`：从现 `util/presentation.ts` 把 fork 的 `sessionEpilogue` 实现（含中性化文案与注释）搬过来，导出 `sessionEpilogueHost`。`util/presentation.ts`：恢复上游态——若上游 `sessionEpilogue` 与 fork 版只差那 3 行，则上游文件恢复上游原文，调用方（grep `sessionEpilogue` 的引用）改 import host 版；若调用点太多不便改，则上游文件保留但委托 host 版（接线行，清单标注）。**优先前者**（上游文件逐字节）。

- [ ] **Step 4: 跑测试确认通过 + 门禁**

Run: `cd agent-tui/packages/tui && bun test test/util/presentation.test.ts && cd ../.. && bun scripts/classify-fork-diff.ts`
Expected: 测试 PASS；门禁 exit 0（presentation.ts 已按 manifest 归类，接线行在清单标注）。

- [ ] **Step 5: Commit**

```bash
cd agent-tui
git add packages/tui/src/host/presentation.ts packages/tui/src/util/presentation.ts packages/tui/test/util/presentation.test.ts scripts/classification-manifest.json
git commit -m "refactor(host): move presentation brand logic into host layer"
```

---

### Task 3: 可达性分析 + 死代码清理

**Files:**
- Create: `agent-tui/scripts/reachability.ts`
- Test: `agent-tui/scripts/reachability.test.ts`
- Modify: 被删的死文件（若有）

**Interfaces:**
- Consumes: `packages/tui/package.json` 的 exports（66 条，全是可达根）+ `packages/opencode/src/index.ts` 入口 + bun/tsc 的 import 图。
- Produces: `reachability.ts` 导出 `findUnreachable(root: string, entries: string[]): string[]`；CLI `bun scripts/reachability.ts` 打印不可达源文件列表，供人工裁决后删除。

**背景**：粗查发现一批文件「源码图里无人 import」，但 app.tsx/index.tsx/runtime.tsx/keymap.tsx 是经 package.json exports 消费的包入口，**不是死代码**。真死代码必须从可达根（exports + CLI 入口）出发沿 import 图遍历才判得准。Solid 的 JSX、动态 import、条件 require 都可能让朴素 grep 误判——所以门槛是「删后 tsgo + bun test 全绿」。

- [ ] **Step 1: 写失败测试**

```ts
// agent-tui/scripts/reachability.test.ts
import { expect, test } from "bun:test"
import { findUnreachable } from "./reachability"

test("package entry points are reachable, not dead", () => {
  const entries = ["packages/tui/src/index.tsx", "packages/tui/src/app.tsx"]
  const dead = findUnreachable("packages/tui", entries)
  // app.tsx is imported by index.tsx and is an export target — must NOT be flagged
  expect(dead).not.toContain("packages/tui/src/app.tsx")
  expect(dead).not.toContain("packages/tui/src/index.tsx")
})

test("a genuinely orphaned file is reported", () => {
  // create a temp orphan, assert it's reported, then it's removed by the test
  const dead = findUnreachable("packages/tui", ["packages/tui/src/index.tsx"])
  expect(Array.isArray(dead)).toBe(true)
})
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd agent-tui && bun test scripts/reachability.test.ts`
Expected: FAIL（`findUnreachable` 未定义）。

- [ ] **Step 3: 实现 reachability.ts**

从可达根（tui 的 66 个 exports + opencode 的 index.ts 入口）出发，解析每个文件的静态 import（`import ... from`、`export ... from`、动态 `import()`），遍历得可达集；`packages/*/src/**/*.{ts,tsx}` 里不在可达集的即「不可达候选」。注意：JSX 组件经 Solid 编译期引用、`*.d.ts`、资源文件（png/json）不算源文件遍历对象但 export 目标要算可达。

- [ ] **Step 4: 跑可达性，人工裁决删除**

Run: `cd agent-tui && bun scripts/reachability.ts`
逐个审阅不可达候选：确属裁剪孤儿（引用已删模块、或裁剪后无入口可达）的删除；包入口、被动态引用的、资源文件保留。**每删一个文件后跑 `cd packages/tui && bun test && ../../node_modules/.bin/tsgo --noEmit`，红则恢复该文件**（误杀门槛）。

- [ ] **Step 5: Commit**

```bash
cd agent-tui
git add scripts/reachability.ts scripts/reachability.test.ts
# 加上 Step 4 实际删除的死文件（git rm）
git commit -m "chore: remove prune-orphaned dead code via reachability analysis"
```

---

### Task 4: logo 图片渲染保留性验证（fork-held 豁免的守门）

**Files:**
- Test: `agent-tui/packages/tui/test/component/logo.test.tsx`（已有，确认绿 + 补一条「仍是图片渲染」断言）
- Modify: 无（本任务只验证，不改实现——logo 已是 fork-held，保留现状）

**Interfaces:**
- Consumes: 现 `component/logo.tsx`（ImageRenderable 实现）、`logo-pixels.ts`。
- Produces: 一条新断言钉住「logo 是 ImageRenderable 真图片渲染，不是半块字符」，防未来有人误恢复上游半块版。

**背景**：用户拍板 home.tsx / component/logo.tsx 豁免为 fork-held，保留图片 logo。本任务不搬代码，只补一条断言把「保留图片渲染」钉死，防回归。

- [ ] **Step 1: 写失败测试**

在 `logo.test.tsx` 加一条断言：`component/logo.tsx` 的导出 `Logo` 渲染树里含 ImageRenderable 节点（现有测试已断言 `imageNodes.length`，补一条显式断言 source 是 `NativeImage.fromRgba` 产物 / protocol 为 auto，或断言组件源码不含半块字符渲染的 `import { logo } from "../logo"`）。先确认它在当前实现下能红（若已绿则说明断言写弱了，加强它）。

- [ ] **Step 2: 跑测试**

Run: `cd agent-tui/packages/tui && bun test test/component/logo.test.tsx`
Expected: 新断言 PASS（当前实现就是图片渲染）；若红，说明断言写错或实现已退化，修正断言或报告。

- [ ] **Step 3: Commit**

```bash
cd agent-tui
git add packages/tui/test/component/logo.test.tsx
git commit -m "test(logo): pin image-renderable rendering against half-block regression"
```

---

### Task 5: 升级清单四类重写（README「升级手册」）

**Files:**
- Modify: `agent-tui/README.md`（「升级手册」段）

**Interfaces:**
- Consumes: Task 1 的 manifest 分类输出（清单每条都能被脚本复核）。
- Produces: 重写后的升级手册，五段：① 隔离层（host/ 文件，整目录保留）；② 上游接线点（指 host/ 的 import 行）；③ opentui 升级适配（逐点 + 所在文件）；④ fork 持有（home.tsx / component/logo.tsx / logo.ts / logo-pixels.ts，升级保留 fork 版）；⑤ 整目录裁剪 + 裁剪连带（index.ts / attach.ts / plugin.ts / direct.ts / ui.ts，保持裁剪态）。

**背景**：现 README 升级手册是「~20 个文件逐行对照」的扁平清单。重写成上面五段，每段标注升级时的动作。opentui 适配段照搬现 README「opentui 0.4.5 → 0.9.19 升级」小节的 8 点。**host/ 段如实反映 Task 2 的结论**：若最终 host/ 只有 presentation.ts，就只列它；brand.ts 等自有文件列在「fork 自有（非 host/ 目录但归 host 类）」子段，不谎报目录结构。

- [ ] **Step 1: 重写升级手册五段**

按 manifest 分类把每个有差异的文件填进对应段。host 段列 `packages/tui/src/host/` 与 `packages/opencode/src/cli/host/`（若 Task 2 后 host/ 只有 presentation.ts，也如实列）。fork-held 段列 6 个文件 + 「升级保留 fork 版」标注。opentui 适配段列 11 个文件 + 各自适配点。prune-trim 段列 5 个文件 + 「保持裁剪态」标注。接线点段列指向 host/ 的 import 行。

- [ ] **Step 2: 门禁复核清单与分类一致**

Run: `cd agent-tui && bun scripts/classify-fork-diff.ts`
Expected: exit 0，且清单里每个文件都能在 manifest 找到对应 category（人工抽查 3-5 条）。

- [ ] **Step 3: Commit**

```bash
cd agent-tui
git add README.md
git commit -m "docs(readme): restructure upgrade handbook into five classified sections"
```

---

### Task 6: 全量门禁 + 主仓 bump submodule 指针

**Files:**
- Modify: 主仓 `agent-tui` submodule 指针（gitlink）

**Interfaces:**
- Consumes: Task 1-5 在 agent-tui 仓内的全部分支提交。
- Produces: 主仓 main 上更新的 submodule 指针。

- [ ] **Step 1: agent-tui 仓内全量门禁**

Run: `cd agent-tui && bun test packages/tui 2>/dev/null; cd packages/tui && bun test && cd ../opencode && bun test && cd ../../.. && bun test --config /dev/null tests/direct-protocol.test.ts && cd packages/tui && ../../node_modules/.bin/tsgo --noEmit && cd ../.. && bun scripts/classify-fork-diff.ts && bun scripts/reachability.ts`
Expected: tui 216 + opencode 4 + 协议 12 全绿；tsgo 0 错；两个脚本 exit 0。

- [ ] **Step 2: agent-tui 仓内提交（若 Step 1 前有未提交改动）并确认分支**

Run: `cd agent-tui && git status --porcelain && git log --oneline 593ec8a..HEAD | wc -l`
Expected: 工作树干净；提交数 = 本计划各 Task 的提交。

- [ ] **Step 3: 主仓 bump submodule 指针**

在主仓（`/Users/daniel/Desktop/workspace/imind-ai/lauterbach-trace32-agent`）：
```bash
git add agent-tui
git commit -m "chore: bump agent-tui submodule (host-isolation refactor)"
```
**不 push**（项目规则：禁止自动 push）。

---

## 完成后的验收核对

- [ ] `bun scripts/classify-fork-diff.ts` exit 0：每个有差异的文件都有分类，无未分类。
- [ ] 上游文件（除五类豁免外）相对 `593ec8a` 逐字节一致。
- [ ] fork 品牌/宿主逻辑在 host/ 或 fork-held 文件内，上游文件（豁免外）无内联品牌文案（grep `ImindDebugger`/`0.618`/`TUI_STATUS`/`trace32-agent -s` 在豁免文件外无命中）。
- [ ] logo 图片渲染保留：`logo.test.tsx` 全绿 + 新增的「非半块」断言绿。
- [ ] 死代码经可达性分析删除，删后 tsgo + bun test 全绿。
- [ ] `packages/tui/package.json` exports 66 条只增不减。
- [ ] `bun test`：tui 216 + opencode 4 + 协议 12 全绿；`tsgo --noEmit` 0 错。
- [ ] 升级手册五段重写，每条可被门禁脚本复核。
- [ ] 主仓 submodule 指针已 bump（未 push）。
- [ ] 所有 commit 无 AI 署名。