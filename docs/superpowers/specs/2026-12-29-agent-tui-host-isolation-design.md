# agent-tui 隔离层重构设计（host-isolation refactor）

> 消费方：主仓 lauterbach-trace32-agent。本设计针对 **agent-tui submodule**（imind-lab/agent-tui，opencode v1.19.5 的 vendored fork，钉 tag v0.1.3 + 1 commit）。重构发生在 agent-tui 仓内，主仓只 bump submodule 指针。

## 意图与为什么

agent-tui 是 opencode v1.19.5 全树 vendored 进 git 的 fork（骨架 commit `593ec8a`，无共享 git 历史，上游 remote 不在）。升级从来不是 `git merge`，而是 README「升级手册」里的手工流程：把新版 opencode 树与本仓 diff，逐文件对照一张「全部改动面」清单。

两个痛点：

1. **裁剪后死代码**：第一轮裁剪（server/acp/provider/account/agent/session 大部，~380 文件）之后，残留孤儿 import、残留分支、不可达文件，靠 grep 判不准（包入口文件经 package.json exports 被消费，源码图里「无人 import」≠ 死）。
2. **「我改过的」和「上游的」分不开**：fork 的改动散在 ~25 个文件里，其中 ~16 个是**嵌在上游文件内部**的改动。升级时这 16 个文件要逐行对照，是升级成本的主要来源，也是「哪些是品牌改动、哪些是上游自带」最容易看混的地方。

目标：把 fork 的**品牌/宿主改动**从上游文件里收编进一个明确的隔离层，让上游文件恢复逐字节上游态（**活常量除外——见「验收标准」里 2026-12-29 的修正**）；升级清单从「~16 个文件逐行对照」缩成「隔离层 + 几行接线 + 一类单独标注的升级适配」。

## 目标 / 非目标 / 反目标

**目标**
- fork 的品牌/宿主逻辑全部住进隔离层（自有文件），上游文件恢复逐字节上游态。**修正（2026-12-29，Task 6）**：逐字节态只对「fork 改动是死副本」的文件成立；被生产代码读取的**活常量**做不到，只能收到「上游文件内无 fork 品牌字面值、只剩 import/re-export 接线」这一档。当前仅 `packages/opencode/src/cli/ui.ts` 属此例外（`logo()` 活读 `BRAND_NAME`）。
- **保留 logo 显示真图片的逻辑**（`ImageRenderable` + `logo-pixels.ts`，Kitty/Sixel 真 PNG、回退真彩色块字符）——这是要保留的核心功能，不是清理对象。
- 死代码经可达性分析判定后删除，判定方法可重复（不靠一次性 grep）。
- 升级清单重构：品牌/宿主改动与 opentui 升级适配**分类标注**，升级时一眼可辨。
- 上游公共 API 形状不变（约束 1）。
- fork 逻辑不渗进上游文件内部（约束 2）——品牌/宿主类遵守；升级适配类见下「被迫的例外」。

**非目标**
- 不重构上游文件的内部结构（session/index.tsx 2650 行、prompt/index.tsx 1723 行、app.tsx 1103 行的**内部**拆分不做——那会加大上游 diff 面，违背升级友好）。
- 不改线协议、不改 direct.ts 的 spawn 适配点语义。
- 不升级 opentui 版本（0.9.19 钉死）。
- 不动 sdk/js 的生成代码（23k 行，生成物）。

**反目标**（做了即失败）
- 改上游公共 API 形状（函数签名、组件 props、导出面的**删除或改签名**）。新增导出允许（上游升级时新增导出不冲突）。
- 把品牌逻辑写回上游文件内部。
- 删除任何被可达性分析判为「活」的代码。
- 让测试数量减少或断言放宽。

## 约束

- **上游公共 API 形状不变**（用户裁定）。
- **fork 品牌/宿主逻辑不渗进上游文件内部**（用户裁定）。
- **保留 logo 图片显示逻辑**（用户裁定）。
- 上游基线 = vendored 骨架 commit `593ec8a`（opencode v1.19.5 全树）。判定「上游文件是否恢复逐字节上游态」以它为唯一参照。
- bun 1.4.4；`@opentui/{core,keymap,solid}` 0.9.19（catalog 钉死，两侧同步）。
- 测试门槛：`bun test`（tui 216 + opencode 4 + 协议 12）全绿 + `tsgo --noEmit` 0 错。
- 不动主仓；主仓只 bump submodule 指针。
- commit 不带 AI 署名（项目规则）。

## 方案（Approaches）

**A：隔离层重构（选定）**
上游文件恢复逐字节上游态；fork 的品牌/宿主改动收拢进自有隔离层；上游文件只在入口点留一行「接入隔离层」的调用（沿用上游自带的 `pluginRuntime.Slot` 等接缝，不新造机制）。升级清单缩到最短。
- 代价：隔离层要设计接缝（brand/theme/status/logo 怎么注入上游组件）；个别接缝要动上游文件的 export 面（新增导出，不破坏形状）。
- 这是唯一同时满足两条约束又能把清单做短的路线。

**B：只清死代码 + 清单文档化（弃）**
不搬代码，只删死代码、把升级清单写细。痛点 2 没解决——「我改过的」和「上游的」还是混在一起。

**C：物理分家（fork 文件加前缀/集中目录）（弃）**
清单变短但嵌在上游文件里的品牌改动还得逐行对，痛点 2 只解决一半。

## 关键发现（决定设计形状）

1. **上游 home.tsx 自带 `pluginRuntime.Slot name="home_logo" mode="replace"` 插槽**。fork 现在在插槽里塞 `<Logo />`。隔离层可以沿用这个上游自带的接缝注入 fork 的 Logo，**不需要新造插件机制**——这是最干净的隔离点。
2. **fork 改动面实测 25 个文件**（`git diff --numstat 593ec8a..HEAD`，排除纯删除与 logo-pixels.ts）：
   - **fork 自有新增（9，已干净）**：brand.ts、logo-pixels.ts、script-name.ts、plugin-host.ts、plugin-spec.ts、index.test.ts、logo.png、generate-logo-pixels.py、stub-backend.ts（+ 协议测试 tests/direct-protocol.test.ts）。
   - **品牌/宿主嵌上游（~12，要收编）**：home.tsx（logo 宽度/间距/TUI_STATUS）、component/logo.tsx（ImageRenderable 实现）、logo.ts、util/presentation.ts（中性化文案）、theme/index.ts + context/theme.tsx（owner 参数——见下例外）、app.tsx（exiting 标志）、context/exit.tsx、direct.ts、attach.ts、ui.ts、index.ts、config/plugin.ts。
     **注（2026-12-29，Task 6 复盘）**：上面这份清单当时**低估**了「嵌在上游文件里的品牌逻辑」——它把 `ui.ts` 归进了这一栏，但随后的关键发现（见下）与 ledger 的「唯一嵌在上游文件里的品牌逻辑是 presentation.ts 的 3 行」都把它漏掉了。Task 6 实测 `cli/ui.ts` 带着 fork 就地改值的 `BRAND_NAME`，已搬进 `packages/opencode/src/cli/host/brand.ts`，上游文件只剩两行接线。`ui.ts` 与 `util/presentation.ts` 的区别在于前者是**活常量**（`logo()` 读它），故只能收到「无字面值 + 接线」这一档，不能逐字节恢复。
   - **opentui 升级适配（被迫改上游，见下）**：SyntaxStyle owner 参数、requestAnimationFrame polyfill、setTerminalTitle InvalidPhase、keymap 注册路径、box padding、FrameBufferRenderable 退役。
3. **opentui 升级适配挪不进隔离层**：这些是 opentui 库 API 变了被迫改的，调用点就在上游文件内部（如 `theme/index.ts` 的 `generateSyntax(theme, owner)` 加参数）。硬搬进隔离层等于没隔离。**裁定：升级适配类保留在上游文件内，但在升级清单里单独标成「升级适配」一类，与品牌改动分开。** 用户已确认此划分。
4. **logo 图片渲染与「逐字节恢复」直接冲突（builder check 抓到，用户拍板）**：上游 `component/logo.tsx` 是**半块字符 logo**（`import { logo } from "../logo"`），fork 换成 ImageRenderable 真图片渲染；且上游 home.tsx 的 Slot 默认子内容 `<Logo />` 无 width prop，fork 的 Logo 要 `width={61.8%}`。要让这两个文件逐字节恢复，就得恢复半块 logo、丢掉图片 logo——与「保留图片 logo」直接冲突。**裁定（用户拍板）：`home.tsx` 与 `component/logo.tsx` 豁免为「fork 持有文件」**——不追求逐字节恢复，保留 fork 版（图片 logo + width 接线），在升级清单里标为「fork 持有，升级时保留 fork 版」。其余上游文件仍逐字节恢复。不养半块死代码、不造跨包插槽注册。
5. **裁剪连带改动是第三类，不是品牌/宿主（builder check 抓到）**：`index.ts`（23→1 个 command 注册）、`attach.ts`（删 HTTP/mini/replay 分支）、`config/plugin.ts`（`@/plugin/shared`→`./plugin-spec`）里的改动是**裁剪删模块的连带 import 修复**，既非品牌改动也非 opentui 适配。逐字节恢复它们 = import 已删模块 = 构建崩。**裁定：验收标准加第三类豁免「裁剪连带（structural trim）」**——这些文件保持裁剪态，在升级清单「整目录裁剪」段记录，**不**给隔离层造 stub 复活已删模块。

## 设计：隔离层结构

隔离层 = agent-tui 仓内一组**自有文件**，承载全部品牌/宿主差异。命名约定：文件放 `packages/tui/src/host/` 与 `packages/opencode/src/cli/host/`（新目录），上游文件不进这个目录。

### tui 包（packages/tui/src/host/）

| 隔离层文件 | 承载 | 从哪收编 |
|---|---|---|
| `host/brand.ts` | `BRAND_NAME`/`BRAND_VERSION`/`BRAND_LABEL` | 现 `src/brand.ts`（已是自有，移入 host/ 归位） |
| `host/logo.tsx` | `LogoImageRenderable` + `Logo({width})`（ImageRenderable 真图片渲染，**保留**） | 现 `src/component/logo.tsx` |
| `host/logo-pixels.ts` | `logoImage` RGBA8 像素数据 | 现 `src/logo-pixels.ts`（生成物，勿手改） |
| `host/home-layout.ts` | logo 宽度 61.8% 黄金比例、间距、预留块高度 8 | 现 home.tsx 内联的 `logoTargetWidth` 等 |
| `host/startup-status.ts` | `TUI_STATUS` env / `~/.agent-tui/tui_status.json` 轮询与渲染 | 现 home.tsx 内联的 `StartupStatus` |
| `host/presentation.ts` | 会话续接提示中性化（`trace32-agent -s <id>`） | 现 `util/presentation.ts` 的 fork 改动 |

> **logo 例外（用户拍板，见关键发现 #4）**：`home.tsx` 与 `component/logo.tsx` **不**收编进 host/，豁免为「fork 持有文件」——保留 fork 版（图片 logo + width 接线），升级清单标「fork 持有，升级时保留 fork 版」。`host/logo.tsx` / `host/logo-pixels.ts` 是否仍需独立存在，取决于实现时 component/logo.tsx 保留 fork 版后是否还有别处引用；若无，logo 实现直接留在 fork 持有的 component/logo.tsx，不另设 host/ 副本（避免两份 logo 实现漂移）。

### opencode 包（packages/opencode/src/cli/host/）

| 隔离层文件 | 承载 | 从哪收编 |
|---|---|---|
| `host/script-name.ts` | `SCRIPT_NAME`/`SCRIPT_NAME_PREFIX` | 现 `src/cli/script-name.ts`（已自有，归位） |
| `host/plugin-host.ts` | no-op 插件宿主 | 现 `src/cli/tui/plugin-host.ts`（已自有，归位） |
| `host/direct.ts` | 直连运输层（spawn 行 + 帧循环 + REST 关联表 + hello/rest 超时） | 现 `src/cli/tui/direct.ts` |
| `host/brand.ts` | CLI 品牌常量 | 现 `src/cli/ui.ts` 的 fork 改动 |

### 上游文件怎么接隔离层（接缝）

原则：**上游文件只在「上游本来就留了接缝」的地方接一行，不新造机制。**

- **home.tsx**：上游自带 `pluginRuntime.Slot name="home_logo" mode="replace"`。fork 的 `Logo` 经隔离层提供，插槽内容指向 `host/logo.tsx`。logo 宽度/间距/预留块高度、`StartupStatus` 这些**布局参数**经隔离层的 `host/home-layout.ts` / `host/startup-status.ts` 提供——上游 home.tsx 恢复上游态后，这些参数从哪来？见下「布局参数的注入」。
- **brand / script-name / plugin-host / direct**：上游文件（index.ts、attach.ts、ui.ts、config/plugin.ts）import 隔离层对应文件，替换原来内联的 fork 改动。这些上游文件本来就有 import 点，改成指向 host/ 即可，**不改上游 API 形状**。
- **presentation.ts**：上游文件调隔离层的中性化函数，或隔离层包一层。

### 布局参数的注入（home.tsx 的核心难题）

上游 home.tsx 恢复逐字节上游态后，它内联的 `logoTargetWidth`（61.8%）、预留块高度 8、间距 1 行、`StartupStatus` 都没了。但 logo 宽度依赖 `promptMaxWidth()`，是 home.tsx 内部的响应式值。三个办法：

- **(a) 整段 home 布局搬进隔离层**：fork 维护自己的 `host/home.tsx`，上游 home.tsx 弃用。代价：升级时上游 home.tsx 的改动（如果有）要手动merge进 fork 版——**这违背「上游文件恢复上游态」**，因为 fork 实际不再用上游 home.tsx。
- **(b) 用上游自带接缝注入**：logo 经 `home_logo` Slot 注入（上游自带）；宽度/间距经一个 fork 自有的布局包装组件，在 Slot 内组合。`StartupStatus` 经某个上游已有的 Slot 或 fork 包装注入。**尽量走这条路**——它让上游 home.tsx 真正逐字节上游态。
- **(c) 上游 home.tsx 保留最小接线**：上游文件里留几行 import 隔离层 + 传参。这是「一行接入」的底线形态，可接受但接缝多于 (b)。

**裁定：优先 (b)，(b) 走不通的个别参数退到 (c)。** 设计文档不预先锁死每个参数走哪条，留给实现时逐个接缝核实（哪些上游 Slot 可用、promptMaxWidth 能否在 Slot 内拿到）。这是「留给 builder」的部分。

### 升级清单重构

README「升级手册」改成四类 + 裁剪段：
1. **隔离层（自有文件）**：列 `host/` 下所有文件。升级时**整目录保留**，不参与上游对照。
2. **上游文件接线点**：列上游文件里指向 host/ 的那几行 import。升级时对照「这几行还在不在、指向对不对」。
3. **opentui 升级适配**：单独一类，列每个适配点（owner 参数、rAF、setTerminalTitle、keymap、padding）+ 所在上游文件。**标注：这些是 opentui 版本带来的，与品牌无关；升级 opentui 时才需重对，升级 opencode 上游时它们应保持。**
4. **fork 持有文件**：`home.tsx`、`component/logo.tsx`（图片 logo + width 接线）。**标注：升级时保留 fork 版，不恢复上游半块 logo**；若上游这两个文件有改动，手动 merge 进 fork 版。
5. **整目录裁剪 + 裁剪连带**：保留现有「整目录裁剪」段，并把 `index.ts`/`attach.ts`/`config/plugin.ts` 的连带 import 修复归进去。**标注：这些文件保持裁剪态，升级时若上游重新引入被裁模块，先裁决再收编。**

## 死代码清理

- **判定方法**：可达性分析，不靠 grep。从各包入口（package.json exports + opencode 的 index.ts）出发，沿 import 图遍历，未被到达的源文件即死代码候选。方法写成可重复的脚本（bun/tsc 的 import 图），进 `tests/` 或 `scripts/` 做回归门禁。
- **删除门槛**：只删可达性分析判死、且 `tsgo --noEmit` 与 `bun test` 全绿的。包入口（index.tsx/app.tsx/runtime.tsx/keymap.tsx 经 exports 消费）**不删**。
- **残留分支**：裁剪后引用已删模块的 import、不可达的分支，随可达性分析一并清。

## 验收标准

- [ ] 上游文件（除四类豁免外）相对 `593ec8a` **逐字节一致**（`git diff 593ec8a..HEAD -- <上游文件>` 为空）。四类豁免：① 隔离层接线点（指向 host/ 的 import 行）；② opentui 升级适配点；③ **fork 持有文件**（`home.tsx`、`component/logo.tsx`——保留图片 logo，升级清单标「fork 持有」）；④ **裁剪连带**（`index.ts`、`attach.ts`、`config/plugin.ts` 等因裁剪删模块而改 import 的文件，保持裁剪态，清单「整目录裁剪」段记录）。每类豁免都在升级清单里 enumerable。
- [ ] **上游文件内不含 fork 品牌「字面值」，只允许 import/re-export 接线行**（grep brand 文案 / `0.618` / `TUI_STATUS` 在豁免文件外无命中）。品牌常量与宿主逻辑本体全部住在 `host/` 自有文件内。

  **本条的措辞是 2026-12-29 Task 6 修正过的**，原文写作「fork 品牌/宿主逻辑全部在 `host/` 目录内，上游文件内无内联品牌逻辑」——那个更强的说法是**假的**，实现中才发现，此处如实记：

  - **设计时的错误假设**：以为「嵌在上游文件里的 fork 品牌逻辑」只有 `util/presentation.ts` 的 3 行。实际上 `packages/opencode/src/cli/ui.ts` 也带着一个品牌常量（基线第 5 行 `export const BRAND_NAME = "SudoDebugger"`，fork 就地改值为 `ImindDebugger`）。Task 6 发现并把它搬进了 `packages/opencode/src/cli/host/brand.ts`。
  - **「逐字节一致」不可能对所有上游文件成立**。它只在「fork 改动是**死副本**」时可行：`util/presentation.ts` 的 `sessionEpilogue` 在调用方改指 host 版后零引用，故能恢复逐字节一致（已验证 SHA256 与基线相同）。而**活常量**不行——`cli/ui.ts` 的 `BRAND_NAME` 被同文件的 `logo()` 读取，`logo()` 又在生产路径上（`index.ts:17` → `UI.logo()` → stderr）。把 `cli/ui.ts` 恢复逐字节一致就等于把 `SudoDebugger` 放回生产输出。已实证：还原后 `bun test` 3 pass / 1 fail，`bun src/index.ts --help` 打印 `SudoDebugger v0.1.0`。
  - **因此本条的可达不变量是**：上游文件里不出现 fork 品牌**字面值**（`SudoDebugger` / `ImindDebugger` 皆不可有），只出现指向 `host/` 的 import 与 re-export 接线。当前两个案例：`packages/tui/src/util/presentation.ts` **逐字节一致**（死副本）；`packages/opencode/src/cli/ui.ts` **带两行接线**（`logo()` 是活的，做不到零 diff）。
  - **门禁**：`scripts/classify-fork-diff.test.ts` 钉住 `cli/ui.ts` 不含任何品牌字面值且两行接线在位；`util/presentation.ts` 另钉 `upstream-identical`。
- [ ] **logo 图片显示逻辑保留**：`host/logo.tsx`（或 fork 持有的 `component/logo.tsx`）的 ImageRenderable 真图片渲染 + logo-pixels.ts 像素数据在，`test/component/logo.test.tsx` 绿。
- [ ] 死代码经可达性分析判定并删除，分析方法可重复（有脚本/测试）。
- [ ] 升级清单四类重构完成：隔离层 / 接线点 / 升级适配 / fork 持有 + 裁剪连带，分类标注。
- [ ] `bun test`：tui 216 + opencode 4 + 协议 12 全绿（数量不减）；`tsgo --noEmit` 0 错。**实测（2026-12-29，Task 6）**：tui **217 pass + 1 skip**（Task 4 加了 1 个测试）、opencode 4、协议 12、`scripts` 23；全部达标，数量只增不减。
- [ ] 上游公共 API 形状不变（导出面只增不改签名；`./logo` 等公开导出保留）。
- [ ] commit 无 AI 署名。

## 留给 builder 的

- home.tsx 布局参数（宽度/间距/预留块/StartupStatus）每个走 (b) 还是 (c)，逐个接缝核实后定。
- 可达性分析脚本的具体实现（tsc import 图 vs bun 内建）。
- 隔离层文件的精确切分（上表是建议，允许按实际依赖微调，但「品牌/宿主全在 host/」这条不让）。
- 升级清单三类重写时，每个适配点的精确描述。

## 风险

- **上游 home.tsx 逐字节恢复 vs 布局参数注入**是最大技术不确定点：若上游 home.tsx 的 Slot 不足以注入全部布局参数，(b) 退 (c)，接缝变多。可接受，但要在清单里如实记。**注：home.tsx 已被裁定为 fork 持有文件（见关键发现 #4），布局参数宽度/间距直接留在 fork 版 home.tsx 内，此风险对 home.tsx 本身消解；剩余上游文件若需注入布局参数仍适用 (b)→(c)。**
- **可达性分析误杀**：动态 import、条件 require、Solid 的 JSX 编译期引用可能让静态分析漏判。门槛是「删了之后 tsgo + bun test 全绿」，误杀会红，不会静默。
- **升级适配与品牌改动的边界**：个别文件可能两类改动都有（如 theme/index.ts 既有 owner 参数适配、又可能被品牌牵连）。清单里如实双标。
- **fork 持有文件的升级成本**：home.tsx / component/logo.tsx 升级时要手动 merge 上游改动进 fork 版。这两个文件上游改动频率低（logo 是上游稳定区），可接受；清单里标清「fork 持有」让升级者不遗漏。