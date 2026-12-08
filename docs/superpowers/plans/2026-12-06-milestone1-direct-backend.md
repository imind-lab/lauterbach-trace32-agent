# Milestone 1 — Direct Backend Skeleton Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 交付一个无需硬件/LLM 的 Rust 直连后端骨架 + vendored TUI，使 TUI 能启动并连上后端，安全分级纯逻辑与直连协议契约全部由测试钉死。

**Architecture:** 双进程。前端是 vendored opencode TUI（TS/Solid，bun 跑）；后端是 Rust 二进制（`trace32-agent --direct`），通过 stdin/stdout NDJSON 与 TUI 通信。M1 后端：帧循环 + REST 分发（内存形状，不驱动 LLM）+ 配置 + 安全分级纯逻辑。

**Tech Stack:** Rust edition 2024 / `rust-version = "1.100"`；依赖 `serde`/`serde_json`（+ unix 下 `libc`）。前端 bun（钉 1.4.4，本机 1.3.13）。

**Spec:** `docs/specs/2026-12-06-milestone1-direct-backend.md`（本计划的权威来源，执行者必须同时读 spec）。

## Global Constraints

- Rust **edition 2024**，`rust-version = "1.100"`。
- **stdout 纯净**：直连后端进程 fd1 重定向到 NUL，只用一个私有 fd 写协议帧（FR-8.1，NFR-1）。
- **不监听任何端口**（NFR-3）。
- **stdin 强制 UTF-8**，坏字节以 U+FFFD 顶替、不抛（FR-8.3，NFR-2）。
- 常量精确值：`PROVIDER_ID="t32"` `MODEL_ID="trace32"` `AGENT_ID="trace32"` `PROJECT_ID="t32proj"` `VERSION="1.19.5"` `PROVIDER_DISPLAY_NAME="sudo"` `MCP_SERVER_NAME="lauterbach-trace32-mcp"`（IF-3）。
- 暂停执行工具名是 **`break_`**，不是 `break`（IF-6，FR-3.5）。
- 未实现的 REST 路由**返回 404**，绝不返回 200 空对象（FR-7.3）。
- bootstrap 关键路由（`/config/providers` `/provider` `/agent` `/config`）必须 200 + 正确 JSON 类型（数组是数组、对象是对象）。
- **只改本仓**。
- 提交门槛：`cargo test` 全绿 + `cargo clippy --all-targets -- -D warnings` + `cargo fmt --check`。
- 署名：`authors` 只写真实人类作者，禁止 Claude/AI 署名或 `Co-Authored-By`（按用户明确要求与仓库约定）。

## Review Focus（最易出问题的输入/失败模式，每项都要有测试钉住）

1. **REST 返回类型错误**（对象 vs 数组）→ TUI `throwOnError`/`findLast` 直接崩。由 Task 7 形状契约测试钉住每个 bootstrap 路由类型。
2. **stdout 被污染**（任何库 `print`）→ 帧流错乱。由 Task 8 帧写单元测试钉住「只写私有 fd」。
3. **中文 stdin 在非 UTF-8 locale 下乱码/崩** → 由 Task 5/8 的 lossy 解码测试钉住。
4. **地址解析边界**（`dead_beef` 裸串不误判为地址、`0x0800_0000` 下划线剥离、int 十进制直通）→ 由 Task 1 测试钉住。
5. **`break_` / `break` 名称漂移** → 由 Task 2/3 测试钉住 `break_` 归 exec、`break` 不在表内。

---

## File Structure

```
Cargo.toml                       # Task 0
.gitignore                       # Task 0
src/
  lib.rs                         # Task 0（声明全部模块）
  main.rs                        # Task 9（launcher + --direct）
  bin/trace32-cli.rs             # Task 9（占位 CLI）
  config.rs                      # Task 4
  safety/mod.rs                  # Task 0（SafetyProfile）+ 模块声明
  safety/regions.rs              # Task 1
  safety/category.rs             # Task 2
  safety/tiering.rs              # Task 3
  direct/mod.rs                  # Task 0（模块声明）
  direct/protocol.rs             # Task 5
  direct/shape.rs                # Task 6
  direct/rest/mod.rs             # Task 7（dispatch + Core）
  direct/rest/providers.rs       # Task 7
  direct/rest/sessions.rs        # Task 7
  direct/rest/misc.rs            # Task 7
  direct/rest/permission.rs      # Task 7
  direct/server.rs               # Task 8
tests/
  direct_protocol.rs             # Task 10（驱动二进制）
tui/agent-tui/                  # Task 11（前端库，git submodule @ tag v0.1.0；原 vendored 树 2026-12-08 迁移为 agent-tui 依赖）
```

---

### Task 0: 工程脚手架（Scaffold）

**Files:**
- Create: `Cargo.toml`, `.gitignore`, `src/lib.rs`, `src/safety/mod.rs`, `src/direct/mod.rs`, 以及所有模块的空桩文件（regions/category/tiering/config、direct/{protocol,shape,server}、direct/rest/{mod,providers,sessions,misc,permission}），`src/main.rs`、`src/bin/trace32-cli.rs` 空桩。

**Interfaces:**
- Produces: 可编译的空 crate；`src/safety/mod.rs` 里定义 `pub enum SafetyProfile { Readonly, Control, Full }`，带 `impl FromStr`（`"readonly"|"control"|"full"`，非法→Err）和 `impl Display`。`lib.rs` 声明 `pub mod config; pub mod safety; pub mod direct;`。所有桩文件 `pub fn _placeholder() {}`，保证编译通过。
- Produces: `Cargo.toml` 含 `[package] name="trace32-agent" version="0.1.0" edition="2024" rust-version="1.100"`，`authors = ["Daniel Song"]`；`[dependencies] serde={version="1",features=["derive"]} serde_json="1"`；`[target.'cfg(unix)'.dependencies] libc="0.2"`；`[[bin]] name="trace32-agent" path="src/main.rs"`，`[[bin]] name="trace32-cli" path="src/bin/trace32-cli.rs"`。

- [ ] **Step 1: 初始化 git 仓库**（R-2）；写 `.gitignore`（`/target`、`.superpowers/`、`node_modules`）。
- [ ] **Step 2: 写 `Cargo.toml`**（如上）。
- [ ] **Step 3: 写 `src/lib.rs` + 各模块桩 + `SafetyProfile` 定义。**
- [ ] **Step 4: 写 `src/main.rs` / `src/bin/trace32-cli.rs` 空桩 `fn main() {}`。**
- [ ] **Step 5: 运行 `cargo build`，期望通过（编译成功）。**
- [ ] **Step 6: Commit** `chore: scaffold trace32-agent crate`。

---

### Task 1: 受保护内存区（regions）

**Files:**
- Modify/Create: `src/safety/regions.rs`
- Test: 同文件 `#[cfg(test)] mod tests`

**Interfaces:**
- Produces:
  - `pub enum Access { Ro, Rw, Flash, Reserved }`（`Display` → `"ro"|"rw"|"flash"|"reserved"`，`FromStr` 同）。
  - `pub struct MemoryRegion { pub start: u64, pub end: u64, pub name: String, pub access: Access }`，`pub fn new(start,end,name,access) -> Result<Self,String>`（`end<start`→Err）。
  - `pub fn parse_address(raw: &serde_json::Value) -> Option<u64>`：`Value::Number` 整数→按 `as_i64` 十进制本值；`Value::String`→按 FR-2.2（1–2 字母访问前缀剥离、`0x` 前缀剥下划线再按 hex、裸串按 hex、空→None、非法→None）。
  - `pub struct ProtectedRegions { pub regions: Vec<MemoryRegion> }`，方法 `defaults()`, `from_config(&[RegionConfigEntry]) -> Result<Self,String>`, `access_of(&self,u64)->Option<Access>`, `is_protected(&self,u64)->bool`。
  - `pub struct RegionConfigEntry { pub start: serde_json::Value, pub end: serde_json::Value, pub name: Option<String>, pub access: Option<String> }`。

- [ ] **Step 1: 写失败测试**（要点，全部在一个 `mod tests`）：
```rust
#[test] fn parse_hex_and_prefix() {
    use serde_json::json;
    assert_eq!(parse_address(&json!("0x20000000")), Some(0x2000_0000));
    assert_eq!(parse_address(&json!("D:0x20000000")), Some(0x2000_0000));
    assert_eq!(parse_address(&json!("P:0x8000")), Some(0x8000));
    assert_eq!(parse_address(&json!("ND:0x1000")), Some(0x1000));
    assert_eq!(parse_address(&json!("2000")), Some(0x2000));          // bare hex
    assert_eq!(parse_address(&json!("0x0800_0000")), Some(0x0800_0000)); // underscore stripped
}
#[test] fn parse_int_is_decimal_passthrough() {
    use serde_json::json;
    assert_eq!(parse_address(&json!(20000000)), Some(20_000_000));    // NOT 0x20000000
}
#[test] fn parse_rejects_symbols() {
    use serde_json::json;
    assert_eq!(parse_address(&json!("dead_beef")), None);             // bare + underscore → not an address
    assert_eq!(parse_address(&json!("myVar")), None);
    assert_eq!(parse_address(&json!("")), None);
}
#[test] fn defaults_classify() {
    let r = ProtectedRegions::defaults();
    assert!(r.is_protected(0x0800_0000));      // flash
    assert!(r.is_protected(0x1FFF_0000));      // system ro
    assert!(!r.is_protected(0x2000_0000));     // sram rw
    assert_eq!(r.access_of(0x3000_0000), None);// unknown
}
#[test] fn from_config_merges_and_overrides() {
    use serde_json::json;
    let user = vec![RegionConfigEntry{ start: json!("0x20000000"), end: json!("0x2000FFFF"), name: Some("mysram".into()), access: Some("rw".into()) }];
    let r = ProtectedRegions::from_config(&user).unwrap();
    assert!(!r.is_protected(0x2000_0000));     // user rw wins
    assert!(r.is_protected(0x0800_0000));      // default flash retained (not covered by user)
    assert_eq!(r.access_of(0x2001_0000), Some(Access::Rw)); // default sram tail retained
}
#[test] fn from_config_bad_entry_errs() {
    use serde_json::json;
    let bad = vec![RegionConfigEntry{start: json!("nope"), end: json!("0x10"), name: None, access: None}];
    assert!(ProtectedRegions::from_config(&bad).is_err());
}
```
- [ ] **Step 2: `cargo test --lib regions` 确认失败（未实现）。**
- [ ] **Step 3: 实现 `regions.rs`**（按 IF-7 精确默认表）。
- [ ] **Step 4: `cargo test --lib regions` 通过。**
- [ ] **Step 5: Commit** `feat(safety): protected regions + address parsing`。

---

### Task 2: 工具分类（category）

**Files:**
- Modify/Create: `src/safety/category.rs`
- Test: 同文件 `#[cfg(test)] mod tests`

**Interfaces:**
- Produces: `pub enum Category { Read, Exec, Breakpoint, Write, Practice, Docs, Connect, Periph, Unknown }`；`pub fn classify_tool(name: &str, schema: Option<&serde_json::Value>) -> Category`。
- 硬编码集合严格按 IF-6；**exec 集合含 `break_`（不含 `break`）**；`list_breakpoints` 在 breakpoint 集合。

- [ ] **Step 1: 写失败测试**：
```rust
#[test] fn hardcoded_classes() {
    assert_eq!(classify_tool("read_memory", None), Category::Read);
    assert_eq!(classify_tool("get_state", None), Category::Connect);   // connect before read prefix? see order
    assert_eq!(classify_tool("list_breakpoints", None), Category::Breakpoint);
    assert_eq!(classify_tool("break_", None), Category::Exec);         // break_ not break
    assert_ne!(classify_tool("break", None), Category::Read);          // 'break' not a real tool; must never be Read
    assert_eq!(classify_tool("write_register", None), Category::Write);
    assert_eq!(classify_tool("evaluate_expression", None), Category::Practice);
    assert_eq!(classify_tool("snapshot", None), Category::Read);       // exact read
    assert_eq!(classify_tool("run_command", None), Category::Practice);
    assert_eq!(classify_tool("load_per_file", None), Category::Periph);
}
#[test] fn schema_fallback_fail_closed() {
    use serde_json::json;
    let w = json!({"properties":{"address":{"type":"string"},"value":{"type":"integer"}}});
    assert_eq!(classify_tool("frobnicate", Some(&w)), Category::Write);
    assert_eq!(classify_tool("totally_new", None), Category::Unknown);  // fail-closed
}
```
> 注意：`get_state`/`ping` 同时出现在 connect 与精确 read；分类顺序必须让 connect 先命中（`ping` 归 connect）。测试按此断言。
- [ ] **Step 2: `cargo test --lib category` 失败。**
- [ ] **Step 3: 实现 `category.rs`**（顺序：breakpoint→write→practice→connect→docs→exec→periph→精确/前缀 read→schema 回退）。
- [ ] **Step 4: `cargo test --lib category` 通过。**
- [ ] **Step 5: Commit** `feat(safety): tool category classification`。

---

### Task 3: 档位派生（tiering）

**Files:**
- Modify/Create: `src/safety/tiering.rs`
- Test: 同文件 `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: `crate::safety::category::{classify_tool, Category}`；`crate::safety::regions::{ProtectedRegions, parse_address, Access}`；`crate::safety::SafetyProfile`。
- Produces:
  - `pub enum Decision { Approve, Edit, Reject }`
  - `pub enum GateWhen { Always, AddressBearing }`
  - `pub struct Gate { pub allowed_decisions: Vec<Decision>, pub when: GateWhen }`
  - `pub struct TierResult { pub kept: Vec<String>, pub excluded: Vec<String>, pub interrupt: std::collections::BTreeMap<String, Gate> }`
  - `pub fn apply_profile(all_tools: &[String], profile: &SafetyProfile, regions: &ProtectedRegions) -> TierResult`
  - `pub fn is_sensitive_write(args: &serde_json::Value, regions: &ProtectedRegions) -> bool`（FR-4.6，含 `_write_size_bytes` 内部逻辑）。
  - 敏感写集合 `{write_memory_typed,write_variable,write_memory}`；泛 gate 的 `allowed_decisions=[Approve,Edit,Reject]`。

- [ ] **Step 1: 写失败测试**：
```rust
fn tools() -> Vec<String> { ["read_memory","get_state","set_breakpoint","break_","go","step","write_register","write_memory_typed","run_command","unknown_x","load_per_file"].iter().map(|s|s.to_string()).collect() }
#[test] fn readonly_keeps_reads_only() {
    let r = apply_profile(&tools(), &SafetyProfile::Readonly, &ProtectedRegions::defaults());
    assert!(r.kept.contains(&"read_memory".into()));
    assert!(r.kept.contains(&"get_state".into()));
    assert!(!r.kept.contains(&"set_breakpoint".into()));
    assert!(!r.kept.contains(&"break_".into()));
    assert!(!r.kept.contains(&"write_register".into()));
    assert!(!r.kept.contains(&"unknown_x".into()));
}
#[test] fn control_keeps_exec_breakpoint_gates_highrisk() {
    let r = apply_profile(&tools(), &SafetyProfile::Control, &ProtectedRegions::defaults());
    assert!(r.kept.contains(&"set_breakpoint".into()));
    assert!(r.kept.contains(&"break_".into()));
    assert!(r.kept.contains(&"step".into()));
    assert!(!r.kept.contains(&"write_register".into()));   // write excluded in control
    assert_eq!(r.interrupt.get("go").unwrap().when, GateWhen::Always);
    assert!(!r.interrupt.contains_key("step"));            // low-risk step not gated
}
#[test] fn full_keeps_writes_with_address_gate() {
    let r = apply_profile(&tools(), &SafetyProfile::Full, &ProtectedRegions::defaults());
    assert!(r.kept.contains(&"write_register".into()));
    assert!(r.kept.contains(&"unknown_x".into()));         // unknown kept+gate in full
    assert!(r.interrupt.contains_key("unknown_x"));
    assert_eq!(r.interrupt.get("write_memory_typed").unwrap().when, GateWhen::AddressBearing);
    assert_eq!(r.interrupt.get("write_register").unwrap().when, GateWhen::Always);
}
#[test] fn sensitive_write_address_gate() {
    use serde_json::json; let reg = ProtectedRegions::defaults();
    assert!(is_sensitive_write(&json!({"address":"D:0x08000000","type":"32"}), &reg)); // flash
    assert!(!is_sensitive_write(&json!({"address":"D:0x20000000","type":"32"}), &reg)); // sram
    assert!(is_sensitive_write(&json!({"address":"D:0x2001FFFE","type":"64"}), &reg));  // tail write crosses out of sram
    assert!(is_sensitive_write(&json!({"symbol":"foo"}), &reg));                        // no address → intercept
}
```
- [ ] **Step 2: `cargo test --lib tiering` 失败。**
- [ ] **Step 3: 实现 `tiering.rs`**（严格照 FR-4 / 安全分级表）。M1 无 probe：未知覆盖→True。
- [ ] **Step 4: `cargo test --lib tiering` 通过。**
- [ ] **Step 5: Commit** `feat(safety): profile tiering with address gate`。

---

### Task 4: 配置解析（config）

**Files:**
- Modify/Create: `src/config.rs`
- Test: 同文件 `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: `crate::safety::SafetyProfile`；`crate::safety::regions::{ProtectedRegions, RegionConfigEntry}`。
- Produces:
  - `pub struct Config { pub profile: SafetyProfile, pub regions: ProtectedRegions, pub host: String, pub port: u16, pub protocol: String, pub t32sys: std::path::PathBuf, pub hints: Option<std::path::PathBuf>, pub log_dir: Option<std::path::PathBuf> }`
  - `pub fn load(get_env: &dyn Fn(&str)->Option<String>, cwd: &std::path::Path, home: &std::path::Path) -> Result<Config, String>`
  - 优先级（FR-1.1）：`get_env` 直取 > `TRACE32_ENV_FILE` 指向文件 > `<cwd>/.env` > `<home>/.trace32-agent/config.json`（读其 `profile`/`regions`/`host` 等键）> `<home>/.trace32-agent/.env`。`.env` 为 `KEY=VALUE` 行。
  - 非法 `profile` / `port` 返回 `Err`（FR-1.3/1.4）。默认值按 FR-1.2。

- [ ] **Step 1: 写失败测试**（用临时目录与闭包注入 env）：
```rust
#[test] fn env_overrides_and_defaults() {
    let tmp = std::env::temp_dir().join(format!("cfg_{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let env = |k:&str| match k { "TRACE32_PROFILE"=>Some("control".into()), "T32_PORT"=>Some("21000".into()), _=>None };
    let c = load(&env, &tmp, &tmp).unwrap();
    assert_eq!(c.profile, SafetyProfile::Control);
    assert_eq!(c.port, 21000);
    assert_eq!(c.host, "localhost");     // default
    assert_eq!(c.protocol, "TCP");
    std::fs::remove_dir_all(&tmp).ok();
}
#[test] fn dotenv_parsed_when_no_real_env() {
    let tmp = std::env::temp_dir().join(format!("cfg2_{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(tmp.join(".env"), "TRACE32_PROFILE=full\nT32_HOST=1.2.3.4\n").unwrap();
    let c = load(&|_k| None, &tmp, &tmp).unwrap();
    assert_eq!(c.profile, SafetyProfile::Full);
    assert_eq!(c.host, "1.2.3.4");
    std::fs::remove_dir_all(&tmp).ok();
}
#[test] fn invalid_profile_and_port_err() {
    let tmp = std::env::temp_dir().join(format!("cfg3_{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    assert!(load(&|k| (k=="TRACE32_PROFILE").then(|| "bogus".into()), &tmp, &tmp).is_err());
    assert!(load(&|k| (k=="T32_PORT").then(|| "notaport".into()), &tmp, &tmp).is_err());
    std::fs::remove_dir_all(&tmp).ok();
}
```
- [ ] **Step 2: `cargo test --lib config` 失败。**
- [ ] **Step 3: 实现 `config.rs`**。
- [ ] **Step 4: `cargo test --lib config` 通过。**
- [ ] **Step 5: Commit** `feat: config load with env/file precedence`。

---

### Task 5: 直连协议编解码（protocol）

**Files:**
- Modify/Create: `src/direct/protocol.rs`
- Test: 同文件 `#[cfg(test)] mod tests`

**Interfaces:**
- Produces:
  - `pub fn encode(frame: &serde_json::Value) -> Vec<u8>`：紧凑 JSON（`serde_json::to_vec`）+ `\n`；非 ASCII 原样（serde_json 默认不转义非 ASCII）。（Rust `String` 恒为合法 UTF-8，FR-5.1 的坏字节分支在 Rust 侧天然满足。）
  - `pub fn decode_line(line: &str) -> Option<serde_json::Value>`：trim 后空→None；坏 JSON→None。
  - `pub fn split_lines(bytes: &[u8]) -> Vec<String>`：按 `\n` 切，utf8_lossy 解码（坏字节→U+FFFD），末尾无换行尾巴也产出，丢弃空行。

- [ ] **Step 1: 写失败测试**：
```rust
#[test] fn encode_compact_newline_and_chinese() {
    use serde_json::json;
    let b = encode(&json!({"kind":"event","frame":{"payload":{"text":"寄存器"}}}));
    assert_eq!(*b.last().unwrap(), b'\n');
    let s = String::from_utf8(b).unwrap();
    assert!(s.contains("寄存器"));            // not \u escapes
    assert!(!s.contains(": "));                // compact separators
}
#[test] fn decode_bad_returns_none() {
    assert!(decode_line("").is_none());
    assert!(decode_line("   ").is_none());
    assert!(decode_line("{not json").is_none());
    assert!(decode_line("{\"kind\":\"quit\"}").is_some());
}
#[test] fn split_lines_handles_tail_and_invalid_utf8() {
    let mut v = b"{\"a\":1}\n{\"b\":2}".to_vec();
    v.extend_from_slice(&[0xff, b'\n']);       // invalid byte line
    let lines = split_lines(&v);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "{\"a\":1}");
    assert_eq!(lines[1], "{\"b\":2}");          // no trailing newline still yielded
    assert!(lines[2].contains('\u{FFFD}'));     // replaced, not panicked
}
```
- [ ] **Step 2: `cargo test --lib protocol` 失败。**
- [ ] **Step 3: 实现 `protocol.rs`。**
- [ ] **Step 4: `cargo test --lib protocol` 通过。**
- [ ] **Step 5: Commit** `feat(direct): NDJSON protocol encode/decode`。

---

### Task 6: 事件与会话数据形状（shape）

**Files:**
- Modify/Create: `src/direct/shape.rs`
- Test: 同文件 `#[cfg(test)] mod tests`

**Interfaces:**
- Produces:
  - 常量（IF-3）+ `pub fn directory() -> String`（cwd，`\`→`/`）。
  - `pub fn new_id(prefix: &str) -> String`：单调递增 `<prefix>_<17位数字>`（进程内 `AtomicU64` + 毫秒）；连续调用严格递增（字典序=数值序）。
  - `pub fn legacy_frame(etype: &str, data: serde_json::Value) -> serde_json::Value` → `{"payload":{"id","type","properties"}}`。
  - `pub fn make_session(id: Option<&str>, title: Option<&str>) -> serde_json::Value`（IF-8 形状）。
  - `pub fn v1_message_info(msg: &serde_json::Value) -> serde_json::Value`（FR-6.4）。
  - `pub fn envelope(data: serde_json::Value) -> serde_json::Value` → `{"location":{"directory":directory()},"data":data}`。
  - `pub fn default_selection() -> serde_json::Value` → `{"t32":"trace32"}`。

- [ ] **Step 1: 写失败测试**：
```rust
#[test] fn ids_monotonic() {
    let a = new_id("ses"); let b = new_id("ses");
    assert!(a < b, "ids must be strictly increasing: {a} < {b}");
    assert!(a.starts_with("ses_"));
}
#[test] fn session_shape() {
    let s = make_session(Some("ses_1"), Some("标题"));
    assert_eq!(s["id"], "ses_1");
    assert_eq!(s["projectID"], "t32proj");
    assert_eq!(s["agent"], "trace32");
    assert_eq!(s["model"]["providerID"], "t32");
    assert_eq!(s["tokens"]["cache"]["read"], 0);
    assert_eq!(s["slug"], "t32-ses_1");   // slug = "t32-" + last 8 chars of id
}
#[test] fn legacy_frame_shape() {
    use serde_json::json;
    let f = legacy_frame("server.connected", json!({}));
    assert_eq!(f["payload"]["type"], "server.connected");
    assert!(f["payload"]["properties"].is_object());
    assert!(f["payload"]["id"].is_string());
}
```
> `slug` 断言：`make_session(Some("ses_1"),..)` 的 slug 取 id 末 8 字符前加 `t32-`；若 id 短于 8 则用全 id。测试按实现对齐（`"t32-ses_1"`）。
- [ ] **Step 2: `cargo test --lib shape` 失败。**
- [ ] **Step 3: 实现 `shape.rs`。**
- [ ] **Step 4: `cargo test --lib shape` 通过。**
- [ ] **Step 5: Commit** `feat(direct): session/event shapes and monotonic ids`。

---

### Task 7: REST 分派与形状（rest）

**Files:**
- Modify/Create: `src/direct/rest/mod.rs`, `providers.rs`, `sessions.rs`, `misc.rs`, `permission.rs`
- Test: `src/direct/rest/mod.rs` 内 `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: `crate::direct::shape::*`。
- Produces:
  - `pub struct Core { pub sessions: std::collections::BTreeMap<String, serde_json::Value>, pub messages: std::collections::BTreeMap<String, Vec<serde_json::Value>> }`，`pub fn new() -> Self`。
  - `pub fn handle_rest(core: &mut Core, method: &str, path: &str, query: &serde_json::Value, body: &serde_json::Value) -> (u16, serde_json::Value)`。
  - 路由匹配：按 path 段落匹配（无正则）；未命中 → `(404, {"error": format!("no route: {method} {path}")})`。
  - 实现 FR-7.2 全部路由，形状按 IF-4 / IF-9。

- [ ] **Step 1: 写失败测试**：
```rust
#[test] fn bootstrap_routes_200_correct_types() {
    let mut c = Core::new(); let q = json!({});
    let (st, b) = handle_rest(&mut c, "GET", "/config/providers", &q, &json!({}));
    assert_eq!(st, 200);
    assert!(b["providers"].is_array(), "providers must be array");
    assert!(b["default"].is_object());
    let (st, b) = handle_rest(&mut c, "GET", "/agent", &q, &json!({}));
    assert_eq!(st, 200); assert!(b.is_array(), "agent must be array");
    let (st, b) = handle_rest(&mut c, "GET", "/config", &q, &json!({}));
    assert_eq!(st, 200); assert!(b["agent"].is_object());
}
#[test] fn unknown_route_is_404_not_200() {
    let mut c = Core::new();
    let (st, b) = handle_rest(&mut c, "GET", "/nope/xyz", &json!({}), &json!({}));
    assert_eq!(st, 404); assert!(b["error"].is_string());
}
#[test] fn session_lifecycle() {
    let mut c = Core::new();
    let (st, s) = handle_rest(&mut c, "POST", "/session", &json!({}), &json!({"id":"ses_a","title":"T"}));
    assert_eq!(st, 200); assert_eq!(s["id"], "ses_a");
    let (st, _) = handle_rest(&mut c, "POST", "/session", &json!({}), &json!({"id":"ses_a"}));
    assert_eq!(st, 400);                                    // duplicate
    let (st, list) = handle_rest(&mut c, "GET", "/session", &json!({}), &json!({}));
    assert_eq!(st, 200); assert_eq!(list.as_array().unwrap().len(), 1);
    let (st, _) = handle_rest(&mut c, "PATCH", "/session/ses_a", &json!({}), &json!({"title":"新名"}));
    assert_eq!(st, 200);
    let (st, _) = handle_rest(&mut c, "PATCH", "/session/missing", &json!({}), &json!({"title":"x"}));
    assert_eq!(st, 404);
    let (st, _) = handle_rest(&mut c, "POST", "/session/ses_a/prompt", &json!({}), &json!({"text":"hi"}));
    assert_eq!(st, 200);
    let (st, _) = handle_rest(&mut c, "POST", "/session/ses_a/prompt", &json!({}), &json!({"text":"  "}));
    assert_eq!(st, 400);
}
```
- [ ] **Step 2: `cargo test --lib rest` 失败。**
- [ ] **Step 3: 实现各 rest 文件**（providers/sessions/misc/permission + dispatch）。**任何未列路由→404。**
- [ ] **Step 4: `cargo test --lib rest` 通过。**
- [ ] **Step 5: Commit** `feat(direct): REST dispatch and v1 shapes`。

---

### Task 8: 直连服务端帧循环（server）

**Files:**
- Modify/Create: `src/direct/server.rs`
- Test: 同文件 `#[cfg(test)] mod tests`（`FrameWriter` 写私有 fd）

**Interfaces:**
- Consumes: `crate::direct::protocol::{encode, decode_line, split_lines}`；`crate::direct::rest::{Core, handle_rest}`；`crate::direct::shape::legacy_frame`。
- Produces:
  - `pub struct FrameWriter { fd: std::os::unix::io::RawFd }`（`#[cfg(unix)]`），`pub fn write(&self, frame: &serde_json::Value)`（加锁 `Mutex`，`libc::write` 全量写循环）。
  - `pub fn run_server() -> i32`：`#[cfg(unix)]` 用 `libc::dup(1)`+`dup2(devnull,1)` 重定向 fd1，建 `FrameWriter`，写 `hello`、`server.connected`、回放会话 `session.updated`；然后**同步阻塞**读 stdin（`std::io::stdin().lock()` 读字节→`split_lines` 增量）循环分派 `rest`/`quit`；单帧异常→若带 id 回 500。
  - 非 unix：`FrameWriter` 退化为写 stdout（`#[cfg(not(unix))]`）。

- [ ] **Step 1: 写失败测试**（`FrameWriter` 只写指定 fd，不写 stdout）：
```rust
#[cfg(unix)]
#[test] fn frame_writer_writes_only_to_fd() {
    use std::os::unix::io::FromRawFd;
    // 建一个 pipe；FrameWriter 写 pipe 读端可读到帧；stdout 不受影响（结构性保证）。
    let mut fds = [0i32; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    let w = FrameWriter { fd: fds[1] };
    w.write(&serde_json::json!({"kind":"hello","version":"2"}));
    let mut buf = [0u8; 64];
    let n = unsafe { libc::read(fds[0], buf.as_mut_ptr() as *mut _, buf.len()) };
    let s = String::from_utf8_lossy(&buf[..n as usize]).to_string();
    assert!(s.contains("\"kind\":\"hello\"") && s.ends_with('\n'));
    unsafe { libc::close(fds[0]); libc::close(fds[1]); }
}
```
- [ ] **Step 2: `cargo test --lib server` 失败。**
- [ ] **Step 3: 实现 `server.rs`。**
- [ ] **Step 4: `cargo test --lib server` 通过。**
- [ ] **Step 5: Commit** `feat(direct): frame loop with stdout redirect`。

---

### Task 9: 进程入口与启动器（bins）

**Files:**
- Modify: `src/main.rs`, `src/bin/trace32-cli.rs`
- Test: 通过 Task 10 集成测试覆盖 `--direct`；`trace32-cli --version` 由 `tests/direct_protocol.rs` 冒烟断言。

**Interfaces:**
- Consumes: `crate::direct::server::run_server`；`crate::config::load`。
- Produces:
  - `src/main.rs`：解析 `std::env::args()`；含 `--direct` → `std::process::exit(direct::server::run_server())`；否则→launcher：读 `Config`，设 `T32_DIRECT_BACKEND=1`/`T32_BACKEND_BIN`(自身路径)/`T32_DIRECT_CWD`/`TRACE32_LOG_DIR`，`Command::new("bun").args(["src/index.ts","attach","http://t32.direct"]).current_dir("tui/agent-tui/packages/opencode")`，spawn+wait，返回其退出码；前置检查（bun 存在、`node_modules` 存在）失败→打印指引+退出 2。
  - `src/bin/trace32-cli.rs`：`--version` 打印版本；`--one "<text>"` 打印占位响应（`"[m1] would run: <text>"`）退出 0。
- [ ] **Step 1: 实现 `src/main.rs`（含 `--direct` 分支）与 `src/bin/trace32-cli.rs`。**
- [ ] **Step 2: `cargo build` 通过；`cargo run --bin trace32-cli -- --version` 输出版本。**
- [ ] **Step 3: Commit** `feat: launcher and trace32-cli entrypoints`。

---

### Task 10: 集成测试（驱动二进制）

**Files:**
- Create: `tests/direct_protocol.rs`

**Interfaces:**
- Consumes: 二进制 `env!("CARGO_BIN_EXE_trace32-agent")`。

- [ ] **Step 1: 写集成测试**：
```rust
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
#[test] fn handshake_bootstrap_and_quit() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_trace32-agent"))
        .arg("--direct").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let hello: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(hello["kind"], "hello");
    assert_eq!(hello["version"], "2");
    // 期待一个 server.connected 事件
    let mut saw_connected = false;
    for _ in 0..5 {
        line.clear(); out.read_line(&mut line).unwrap();
        let f: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        if f["kind"]=="event" && f["frame"]["payload"]["type"]=="server.connected" { saw_connected = true; break; }
    }
    assert!(saw_connected);
    // rest → rest_reply 关联
    writeln!(stdin, "{}", serde_json::json!({"kind":"rest","id":7,"method":"GET","path":"/config/providers","query":{},"body":{}})).unwrap();
    loop {
        line.clear(); out.read_line(&mut line).unwrap();
        let f: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        if f["kind"]=="rest_reply" { assert_eq!(f["id"], 7); assert_eq!(f["status"], 200); break; }
    }
    // 坏帧不崩：写一行垃圾，再发一条有效 rest
    writeln!(stdin, "garbage not json").unwrap();
    writeln!(stdin, "{}", serde_json::json!({"kind":"rest","id":8,"method":"GET","path":"/agent","query":{},"body":{}})).unwrap();
    loop {
        line.clear(); out.read_line(&mut line).unwrap();
        let f: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        if f["kind"]=="rest_reply" && f["id"]==8 { assert_eq!(f["status"],200); break; }
    }
    writeln!(stdin, "{{\"kind\":\"quit\"}}").unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());
}
```
- [ ] **Step 2: `cargo test --test direct_protocol` 失败（若实现未就绪）。**
- [ ] **Step 3: 修复直至通过**（通常无需改实现，若实现缺陷则修 server）。
- [ ] **Step 4: `cargo test --test direct_protocol` 通过。**
- [ ] **Step 5: Commit** `test: end-to-end direct protocol integration`。

---

### Task 11: 前端 TUI（agent-tui git 依赖；原 vendored 步骤 2026-12-08 迁移，见 docs/superpowers/plans/2026-12-08-agent-tui-extraction.md）

**Files:**
- Create: `tui/agent-tui/`（git submodule，pin tag `v0.1.0`；opencode v1.19.5 fork 裁剪库，6 包）+ 根 `package.json`（bun workspace 引用 6 包 + catalog）
- Modify: `tui/agent-tui/packages/opencode/src/cli/tui/direct.ts`（仅 spawn 行；已在 agent-tui 仓完成）、`tui/agent-tui/packages/tui/src/routes/home.tsx`（仅 placeholder normal；已在 agent-tui 仓完成）

**Interfaces:**
- 无 Rust 接口；运行时 spawn `T32_BACKEND_BIN ?? "trace32-agent" --direct`。

- [x] **Step 1: 以 git 依赖引入 agent-tui**（git submodule `tui/agent-tui` @ tag `v0.1.0`；主仓根 `package.json` 的 `workspaces.packages` 显式列出 agent-tui 6 包、`workspaces.catalog` 从 agent-tui 根拷贝——bun 不解析跨依赖 `workspace:*`/`catalog:`）。新检出：`git submodule update --init` + 根目录 `bun install`。
- [x] **Step 2: 改 `direct.ts` spawn 行**（在 agent-tui 仓）：`spawn(process.env.T32_BACKEND_BIN ?? "trace32-agent", ["--direct"], { cwd, stdio:["pipe","pipe","pipe"], windowsHide:true })`；删除 `backendModule`/`python`/`args` 相关行；其余逻辑不动。
- [x] **Step 3: 改 `home.tsx` placeholder normal** 为调试文案（在 agent-tui 仓）：`["Where did the firmware crash?","Dump 64 bytes at D:0x20000000","Set a breakpoint at main and run"]`；shell 三项保留。
- [x] **Step 4: 冒烟**：根目录 `bun install`（submodule 需已 init）；`cd tui/agent-tui/packages/opencode && bun src/index.ts --version`。前端冒烟不纳入 `cargo test`。
- [x] **Step 5: Commit** `feat(tui): wire direct backend transport, debug placeholders`（2026-12-08：vendored 树迁移为 agent-tui git 依赖，见 Task 7）。

---

### Task 12: 收尾门禁

- [ ] **Step 1: `cargo fmt`**，然后 `cargo fmt --check`。
- [ ] **Step 2: `cargo clippy --all-targets -- -D warnings`** 修到干净。
- [ ] **Step 3: `cargo test`** 全绿。
- [ ] **Step 4: Commit** `chore: fmt + clippy clean`（若 Step1-3 有改动）。

---

## Execution Notes（给控制器的裁决，写入 ledger）

- **并行策略**：Task 11（vendor TUI）与 Rust 任务完全独立 → **后台并行**启动。Rust 任务共享 `Cargo` target 与 git，**串行**执行以避免编译/提交竞态（`Ruling` 记入 ledger）。纯叶子模块（Task 1/2/5/6）彼此文件不相交，可在同一波内并行编辑但**不 commit**，由控制器串行提交——若出现编译竞态则退化为串行。
- **无独立 worktree**：本目录整体即项目（R-2），直接在项目根执行。
