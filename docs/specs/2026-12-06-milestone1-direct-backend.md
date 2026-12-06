# Milestone 1 Spec — 直连后端骨架（Direct Backend Skeleton）

> 状态：草案 → 本文件为**规格驱动开发（SDD）**的规格来源。所有实现任务必须能指回本文件的条目编号（FR-* / NFR-* / IF-*）。
> 日期：2026-12-06。上游行为事实来源：`/Users/daniel/Desktop/workspace/vector-ai/trace32-agent`（只读）。

## 0. 背景、范围与里程碑边界

产品分两层（见 `CLAUDE.md`）：

- **前端 TUI**：vendored opencode TUI（TS/TSX + Solid，bun 运行），尽量不改源码。
- **后端**：Rust（adk-rust 编排 + lauterbach-trace32-mcp），以 **NDJSON 直连协议**把事件与 REST 应答喂给 TUI。

**M1 目标**：交付一个**无需真实 TRACE32 硬件、无需真实 LLM**、可独立测试的骨架，使 TUI 能启动并连上一个 Rust 后端；后端实现直连协议、会话壳、以及安全分级的纯逻辑；所有纯逻辑与协议契约由测试钉死。

**M1 明确不含（留 M2+）**：真实 adk-rust LLM 回合与流式 part、MCP broker 实际连接、审计 JSONL 落盘、只读子 agent、真实 TRACE32 联调、审批的完整 UI 往返（M1 只到 REST 形状层）。

**M1 验收（可执行）**：
1. `cargo test` 全绿；`cargo clippy --all-targets -- -D warnings`、`cargo fmt --check` 通过。
2. 一个 Rust 集成测试**驱动后端二进制**走过：`hello` 握手 → `server.connected` 事件 → bootstrap 关键路由 200 合法形状 → 会话创建/列表/改名/消息 → prompt 落库 → `rest_reply` 关联正确 → `quit`/EOF 优雅退出；坏帧不崩、单帧异常回 500。
3. `bun` 冒烟：vendored TUI 能 `attach` 到后端并完成 bootstrap（脚本或手工验收，不进 CI 断言渲染像素）。

## 1. 术语

- **直连协议 / direct protocol**：TUI 父进程 spawn 后端子进程，二者用 stdin/stdout 两条管道传 **NDJSON**（每帧一行 UTF-8 JSON）。
- **帧 kind**：`hello` / `event` / `rest` / `rest_reply` / `quit`（M1 词表；`prompt`/`permission_reply`/`abort` 经 REST 通道承载，不单独成帧）。
- **bootstrap 关键路由**：TUI 启动时以 `throwOnError` 调用的 REST 路由，任一非 2xx 直接致命退出。
- **档位 / profile**：`readonly`（默认）/ `control` / `full`。

## 2. 功能需求（FR）

### FR-1 配置与环境变量解析
- FR-1.1 解析优先级（高→低）：真实环境变量 > `TRACE32_ENV_FILE` 指定的文件 > `./.env` > `~/.trace32-agent/config.json` > `~/.trace32-agent/.env`。
- FR-1.2 必须解析的键（M1 最小集）：`TRACE32_PROFILE`（默认 `readonly`）、`TRACE32_REGIONS`（JSON 数组）、`T32_HOST`（默认 `localhost`）、`T32_PORT`（默认 `20000`）、`T32_PROTOCOL`（默认 `TCP`）、`T32SYS`（默认 `~/t32`）、`T32_HINTS`、`TRACE32_LOG_DIR`。
- FR-1.3 `PROFILE` 非法值必须报错（不是静默回默认）。
- FR-1.4 `T32_PORT` 非法（非 u16）必须报错。

### FR-2 受保护内存区（regions）
语义逐条对齐参考 `safety/regions.py`：
- FR-2.1 `MemoryRegion { start: u64, end: u64, name: String, access: Access }`，`end` 含端；`start<=end`，`access ∈ {ro,rw,flash,reserved}`；构造校验失败报错。
- FR-2.2 `parse_address`：接受 `0x...`、裸十六进制（`2000`）、访问类前缀（`D:`/`P:`/`ND:` 等 1–2 字母前缀）；`int` 入参按**十进制本值**直通；非地址（符号名）→ `None`；`0x` 前缀的下划线分隔（`0x0800_0000`）须剥离；裸串（无 `0x`）**不**剥下划线（避免 `dead_beef` 被误判为地址）。
- FR-2.3 `ProtectedRegions::defaults()`：内置 STM32-like 表三条：`flash 0x0800_0000..=0x0807_FFFF`、`system 0x1FFF_0000..=0x1FFF_F7FF (ro)`、`sram 0x2000_0000..=0x2001_FFFF (rw)`。
- FR-2.4 `from_config(entries)`：用户项优先（先查），默认项作为回退保留，除非某用户项**完全覆盖**某默认项；缺 `access` 默认 `ro`；`start`/`end` 可为 int 或 hex 串，非法报错。
- FR-2.5 `access_of(addr) -> Option<Access>` 与 `is_protected(addr) -> bool`（`ro|flash|reserved` 为受保护）。

### FR-3 工具分类（category）
语义逐条对齐参考 `mcp/category.py`：
- FR-3.1 `classify_tool(name, schema_opt) -> Category`，`Category ∈ {read,exec,breakpoint,write,practice,docs,connect,periph,unknown}`。
- FR-3.2 硬编码集合优先（精确匹配），顺序：breakpoint → write → practice → connect → docs → exec → periph → 前缀/精确 read；命中即返回。硬编码集合（与参考一致，见 IF-6）含 `list_breakpoints` 归 **breakpoint**（不是 read）。
- FR-3.3 前缀判 read 用带下划线族 `read_ get_ list_ query_ search_ glob_ dump_`；裸词精确 read 集合 `{snapshot, disassemble, backtrace, ping}`。裸词不得用 `startswith` 前缀匹配。
- FR-3.4 硬编码未命中才走 schema 启发式回退：`properties` 含 write-like 字段（`value/new_value/new_state/data/payload/bytes`）或（同时含 `address` 与 `value`）→ write；名字含 `go/run/step/break/reset/trace/halt` token → exec；前缀/精确 read 命中 → read；否则 **unknown（fail-closed）**。write 判定先于 exec 判定。
- FR-3.5 精确工具名：暂停执行工具是 **`break_`**（不是 `break`）。参考硬编码 exec 集合里写的是 `break`（Python 版工具名），**本项目以 broker 真实名 `break_` 为准**，需在 FR-3.2 exec 集合里用 `break_`；同时保留 `break` 不引入（不存在的工具名不列入）。

### FR-4 档位派生（tiering）
语义逐条对齐参考 `safety/tiering.py`：
- FR-4.1 `apply_profile(all_tools, profile, regions, probe_opt) -> TierResult { kept: Vec<String>, excluded: HashSet<String>, interrupt: HashMap<String, Gate> }`。
- FR-4.2 write / practice 类：仅 `full` 档保留，否则排除。保留时：**地址敏感写**（`write_memory_typed`/`write_variable`/`write_memory`，或 schema 推断为 write 且带 `address|expr|expression` 字段）→ 地址门 gate；其余 write/practice（含 `run_command`）→ 泛 gate（always 需审批）。**M1 截断**：参考实现的 `run_command` 首词白名单（配置调试器/只读查询命令免审批，见 `safety/commands.py`）留 M2，M1 一律泛 gate——不影响分级正确性，只影响审批频率。
- FR-4.3 exec / breakpoint 类：`readonly` 排除；`control`+`full` 保留。`go`/`run_until`/`reset` 加 gate（两档都加）；`control/full` 下 `step*`/`break_`/`go_up`/`go_return` 自动放行；不属于硬编码 exec 表的 schema 推断 exec → 保守 gate。
- FR-4.4 unknown 工具、或 periph 写工具（`load_per_file`/`set_practice_macro`）：`readonly`/`control` 排除，`full` 保留并 gate（fail-closed）。
- FR-4.5 read / docs / connect / 只读 periph：所有档保留、不 gate。
- FR-4.6 地址敏感写 gate 判定 `is_sensitive_write(tool_args, regions, probe_opt) -> bool`：无地址→True（拦截）；写入覆盖区间 `[addr, addr+size-1]` 命中受保护区→True；全覆盖在已知 rw 区→False；部分/全未知→probe 或 True。写入宽度从参数推导（`type` 位宽：8→1/16→2/64→8/其它→4；`data` hex 串→`len/2`，最小 1；缺省 4）。
- FR-4.7 Gate 形状：`Gate { allowed_decisions: Vec<Decision>, when: GateWhen }`，`Decision ∈ {Approve, Edit, Reject}`，`GateWhen ∈ {Always, AddressBearing}`（AddressBearing 在调用时用 FR-4.6 求值）。

### FR-5 直连协议编解码（protocol）
- FR-5.1 `encode(frame: &Frame) -> Vec<u8>`：紧凑 JSON（`separators=(",",":")`）+ `\n`；非 ASCII **原样保留**（不转义中文）；编码遇坏字节以 U+FFFD 顶替而非失败。
- FR-5.2 `decode_line(line: &str) -> Option<Frame>`：空行→`None`；坏 JSON→`None`（不抛）。
- FR-5.3 `iter_lines`：按 `\n` 切行逐行产出，坏行跳过；末尾无换行尾巴也产出。

### FR-6 事件与会话数据形状（shape）
逐条对齐参考 `direct/modeling.py`：
- FR-6.1 常量：`PROVIDER_ID="t32"`、`MODEL_ID="trace32"`、`AGENT_ID="trace32"`、`PROJECT_ID="t32proj"`、`VERSION="1.19.5"`；`DIRECTORY = 当前工作目录`（反斜杠一律转正斜杠）。
- FR-6.2 `legacy_frame(event_type, data) -> { "payload": { "id", "type", "properties" } }`（v1 订阅形状）；`id` 单调递增（`<prefix>_<17位数字>`）。
- FR-6.3 `make_session(id, title) -> Session`：字段 `id/slug/projectID/directory/path/title/agent/model/version/cost/tokens/time`（形状见 IF-8）。
- FR-6.4 `v1_message_info(msg)`：user 角色补 `agent/model/time.completed`；assistant 角色补 `parentID/modelID/providerID/mode/agent/path/cost/tokens`。

### FR-7 REST 分派与形状（rest）
- FR-7.1 `handle_rest(method, path, query, body) -> (status: u16, body: serde_json::Value)`：按 `(method, 正则)` 顺序匹配，未命中→`(404, {"error": "no route: <METHOD> <path>"})`。
- FR-7.2 **M1 必须实现的路由集**（形状见 IF-9）：
  - bootstrap 关键：`GET /config/providers`、`GET /provider`、`GET /agent`、`GET /config`（**必须 200 合法形状**）。
  - 首页/项目壳：`GET /path`、`GET /project/current`、`GET /model`、`GET /model/default`。
  - 实验/辅助：`GET /experimental/capabilities`、`GET /experimental/console`、`GET /mcp`。
  - 会话：`GET /session`、`POST /session`、`GET /session/status`、`GET /session/<sid>`、`PATCH /session/<sid>`、`GET/POST /session/<sid>/message`、`POST /session/<sid>/prompt`、`POST /session/<sid>/abort`、`GET /session/<sid>/{todo,diff,children}`。
  - 审批：`GET /permission`、`POST /permission/<rid>`、`POST /permission/<rid>/reply`。
- FR-7.3 **形状红线**：bootstrap 关键路由必须返回 200 + 合法 v1 形状；**未实现的路由宁可 404 也不要回 200 空对象**（200+非数组会让 TUI 的 `findLast` 在真值对象上抛错杀死进程）。`/experimental/capabilities`、`/experimental/console` 例外——TUI 侧有 catch，404 亦可，但 M1 直接实现为 200 常量。
- FR-7.4 `POST /session` 创建：body 可带 `id/title/agent/model`；`id` 已存在→400；新建后发 `session.created` + `session.updated` 事件。M1 会话存储为**进程内存**（不落盘；落盘留 M2）。
- FR-7.5 `POST /session/<sid>/prompt|message`：抽取文本（`text` 或首个 `type=="text"` 的 part）；空→400；M1 **不驱动 LLM**——落一条 user 消息、发相应事件、返回该 user 消息（或 `{}`）。**这是 M1 的显式功能截断（留 M2 接 adk）**。
- FR-7.6 `PATCH /session/<sid>`：改 title（非空才改）；会话不存在→404。

### FR-8 直连服务端帧循环（server）
- FR-8.1 **stdout 纯净**：进程启动即把 fd1 重定向到 `/dev/null`，保留一个私有 fd 只写协议帧；所有帧写共用一把锁。
- FR-8.2 握手：首帧 `{"kind":"hello","version":"2"}`；随后立即发 `server.connected` 事件，再对每个已存在会话回放 `session.updated`。
- FR-8.3 stdin 泵：daemon 线程用**原始读**（`libc::read(0, buf)` / 或 `std::fs::File::from_raw_fd` 自管缓冲）逐行读取、强制 UTF-8（坏字节→U+FFFD）；EOF 放 `None` 哨兵触发收尾（哨兵放 `finally`，绝不丢）。
- FR-8.4 命令分派：`rest` → `handle_rest` → 写 `rest_reply {kind,id,status,body}`；`quit` → 退出；未知帧忽略。
- FR-8.5 单帧隔离：任一帧处理异常不得杀死进程；带 `id` 的 rest 帧异常仍回 `status:500 {error}`，帧流继续。
- FR-8.6 优雅收尾：`quit`/EOF/异常都执行 shutdown（M1：落内存状态无需落盘，回收资源即可）。

### FR-9 进程入口与启动器（bin）
- FR-9.1 `trace32-agent --direct`：以直连后端模式运行（供 TUI spawn）。
- FR-9.2 `trace32-agent`（默认）：启动器——设置环境变量（`T32_DIRECT_BACKEND=1`、`T32_BACKEND_BIN`、`T32_DIRECT_CWD`、`TRACE32_LOG_DIR`），`exec` `bun src/index.ts attach http://t32.direct`（工作目录 `tui/upstream/packages/opencode`）。前置检查失败打印指引、退出码 2。
- FR-9.3 `trace32-cli`：M1 仅为占位可执行（`--version`、`--one "<text>"` 打印占位响应并退出 0），供 CI 冒烟。

### FR-10 前端 vendored TUI（vendor）
- FR-10.1 从参考 `tui/upstream/` vendored 一份到本仓 `tui/upstream/`，保留构建必需包（`packages/tui`、`packages/opencode`、`packages/core`、`packages/plugin`、`packages/sdk`、`packages/ui`），裁掉非构建目标（`app/console/web/docs/desktop/storybook/...`）。
- FR-10.2 **唯一适配点**：`packages/opencode/src/cli/tui/direct.ts` 的 `spawn(...)` 行改为 spawn 本仓 Rust 后端二进制（`process.env.T32_BACKEND_BIN ?? "trace32-agent"`，参数 `["--direct"]`）；`direct.ts` 其余逻辑逐字不动。
- FR-10.3 **首页 placeholder 改为调试场景文案**（仅改**本仓 vendored 副本** `packages/tui/src/routes/home.tsx`，不改参考 checkout）：normal 三项改为调试语义，shell 三项保留。
- FR-10.4 品牌：vendored `brand.ts` 常量默认继承；M1 不改品牌（留后续）。

## 3. 非功能需求（NFR）

- NFR-1 **stdout 纯净**（FR-8.1）：任何非帧字节都不得进 TUI 的 stdout 管道。M1 用一个单元/集成测试断言「模拟 print 到 stdout 后帧流仍可解析」。
- NFR-2 **UTF-8 强制**：stdin 中文不乱码、坏字节不崩。
- NFR-3 **不监听任何端口**：直连只有一对管道，无 HTTP/SSE server。
- NFR-4 **确定性 id**：会话/事件 id 单调递增（测试可断言排序）。
- NFR-5 **无阻塞 IO 在帧循环**（M1 简单同步即可，不得引入 per-frame 长阻塞）。
- NFR-6 **语言/工具链**：Rust edition 2024，`rust-version = "1.100"`；前端 bun（见 R-1 兼容性裁定）。

## 4. 接口契约（IF，精确值）

### IF-1 帧 schema
- hello：`{"kind":"hello","version":"2"}`
- event：`{"kind":"event","frame":{ "payload": { "id": <str>, "type": <str>, "properties": <obj> } }}`
- rest（TUI→后端）：`{"kind":"rest","id":<num>,"method":<str>,"path":<str>,"query":<obj>,"body":<any>}`
- rest_reply（后端→TUI）：`{"kind":"rest_reply","id":<num>,"status":<num>,"body":<any>}`
- quit：`{"kind":"quit"}`

### IF-2 事件类型（M1）
`server.connected`（data `{}`）、`session.updated`（data `{"info": <Session>}`）、`session.created`（data `{"sessionID","info"}`）、`message.updated`/`message.part.updated`（M1 prompt 落库时发，形状照 v1 message）。

### IF-3 常量
`PROVIDER_ID="t32"` `MODEL_ID="trace32"` `AGENT_ID="trace32"` `PROJECT_ID="t32proj"` `VERSION="1.19.5"` `PROVIDER_DISPLAY_NAME="sudo"` `MCP_SERVER_NAME="lauterbach-trace32-mcp"`。

### IF-4 bootstrap 关键路由精确形状
- `GET /config/providers` → `200 {"providers":[{虚拟 provider}, ...], "default": {<pid>:<mid>}}`；虚拟 provider 形状 `{"id":"t32","name":"sudo","models":{...}}`（M1 至少含 `id/name/models` 三键，models 至少含 `trace32` 条目）。
- `GET /provider` → `200 {"all":[...], "default":{...}, "connected":[<pid>...]}`。
- `GET /agent` → `200 [ { "name"/"id": ..., ...} ]`（至少含 `name` 或 `id`）。
- `GET /config` → `200 {"theme":"opencode","model":<str>,"agent":{"trace32":{"mode":"primary"}},"keybinds":{},"mcp":{},"autoupdate":false,"share":"disabled"}`。

> 实现者注意：精确字段以参考实现为准（`direct/rest/providers.py`、`direct/rest/misc.py`、`direct/modeling.py` 的 `make_provider_v1`/`make_agent_v1`/`default_selection`/`envelope`）。M1 只需「形状合法、类型正确、可被 SDK `throwOnError` 通过」，字段取参考的稳定子集即可，但**类型不能错**（数组必须是数组、对象必须是对象）。

### IF-5 环境变量
见 FR-1.2。启动器注入：`T32_DIRECT_BACKEND=1`、`T32_BACKEND_BIN`、`T32_DIRECT_CWD`、`TRACE32_LOG_DIR`。

### IF-6 分类硬编码表（与参考一致，`break`→`break_`）
- breakpoint：`set_breakpoint delete_breakpoint list_breakpoints set_breakpoint_at_symbol clear_breakpoint`
- write：`write_register write_memory_typed write_variable write_memory write_project_file`（+ KB 写 `record_experience`，M1 可省）
- practice：`run_command run_practice_script evaluate_function evaluate_expression`
- connect：`connect disconnect ping get_state get_message`
- docs：`list_trace32_docs search_trace32_docs trace32_read_doc trace32_read_hints`
- exec：`go break_ step step_asm step_hll step_over go_up go_return run_until reset`
- periph：`list_per_files load_per_file per_read_register get_practice_macro set_practice_macro`
- 精确 read：`snapshot disassemble backtrace ping`；前缀 read：`read_ get_ list_ query_ search_ glob_ dump_`

### IF-7 regions 默认表（精确）
`(0x0800_0000, 0x0807_FFFF, "flash", Flash)`、`(0x1FFF_0000, 0x1FFF_F7FF, "system", Ro)`、`(0x2000_0000, 0x2001_FFFF, "sram", Rw)`。

### IF-8 Session 形状（M1 最小）
`{"id","slug":"t32-<id后8位>","projectID":"t32proj","directory":<DIRECTORY>,"path":"","title","agent":"trace32","model":{"providerID":"t32","modelID":"trace32"},"version":"1.19.5","cost":0,"tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},"time":{"created":<ms>,"updated":<ms>}}`。

### IF-9 会话/审批路由形状（M1）
- `GET /session` → `200 [<Session>...]`
- `POST /session` → `200 <Session>`；已存在 id → `400 {"error":...}`
- `GET /session/status` → `200 {<sid>:{"type":"idle"},...}`
- `GET /session/<sid>` → `200 <Session>`
- `PATCH /session/<sid>` → `200 <Session>`（改 title）；不存在→404
- `GET /session/<sid>/message` → `200 [{"info":<v1 Message>,"parts":[<parts>]}]`
- `POST /session/<sid>/{message,prompt}` → `200 <user message>`；空文本→`400 {"error":"empty prompt"}`
- `POST /session/<sid>/abort` → `200 {"ok":true,"aborted":<bool>}`
- `GET /session/<sid>/{todo,diff,children}` → `200 []`
- `GET /permission` → `200 {"location":{...},"data":[]}`
- `POST /permission/<rid>[/reply]` → `200 {"ok":true,"reply":"once|always|reject"}`

## 5. 安全分级语义（汇总表）

| 类别 | readonly | control | full |
|---|---|---|---|
| read/docs/connect/只读 periph | 保留，不 gate | 保留 | 保留 |
| breakpoint | 排除 | 保留（`list_breakpoints` 也是 breakpoint 类，保留） | 保留 |
| exec | 排除 | 保留；`go/run_until/reset` gate | 保留；同上 gate |
| write/practice | 排除 | 排除 | 保留；地址敏感写走地址门，其余（含 `run_command`）泛门 |
| unknown / periph 写 | 排除 | 排除 | 保留 + gate（fail-closed） |

## 6. 验收标准与测试策略（映射到 NFR/FR）

- **单元测试**（纯逻辑，无 IO）：FR-1 配置优先级与非法值；FR-2 regions 全部边界（含 `0x0800_0000` 下划线、`D:`/`P:` 前缀、int 直通、`dead_beef` 不误判、`from_config` 合并/覆盖）；FR-3 分类表每一类 + `break_` + `evaluate_expression==practice` + `list_breakpoints==breakpoint` + schema 回退 fail-closed；FR-4 tiering 各档 kept/excluded/interrupt + 地址门（SRAM 放行、Flash 拦截、跨区尾写拦截、无地址拦截）；FR-5 编解码（中文原样、坏行 None、无换行尾巴）。
- **形状契约测试**：FR-6/FR-7 每个 bootstrap 路由 200 + 类型正确；未实现路由 404；`POST /session` 重复 id 400；`PATCH` 404。
- **集成测试（驱动二进制）**：FR-8 握手、`server.connected` 回放、rest→rest_reply 关联、坏帧忽略、单帧异常 500、EOF/quit 优雅退出（进程 0 退出码）、**stdout 纯净**（NFR-1）。
- **前端冒烟（脚本/手工）**：`bun install` + `bun src/index.ts --version`；`attach` 到后端完成 bootstrap（无头环境可只验进程不崩）。

## 7. 风险与红线

- **R-1 bun 版本**：参考钉 `bun@1.4.4`，本机 `bun 1.3.13`。裁定：vendored 源码保持上游 `package.json` 的 `packageManager: bun@1.4.4` 不动；本机用 1.3.13 做冒烟，若 JSX/Solid 插件在这版跑不起来，记录并升级 bun（不降级源码约束）。**不阻塞 Rust 侧测试**。
- **R-2 无 git 仓库**：本目录当前不是 git 仓库。裁定：`git init` 建库（首次提交脚手架），以便 TDD 的 commit 纪律与 SDD ledger。工作直接在项目根进行（无独立 worktree——整个目录即项目，无隔离对象）。
- **R-3 prompt 不执行**：M1 的 prompt 只落库不驱动 LLM（FR-7.5）。这是**显式截断**；TUI 会显示用户消息但无 assistant 回复。验收以此为准，不视为缺陷。
- **红线（REST 形状）**：见 FR-7.3。bootstrap 关键路由返回错类型会杀死 TUI 进程。
- **红线（stdout）**：见 NFR-1。

## 8. 未决与后续（M2+）
- adk-rust 接入、真实 LLM 流式 part、MCP broker 连接、审计落盘、审批 UI 往返、子 agent、会话落盘（`--db`）、真实 TRACE32 联调。
