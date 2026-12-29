//! MCP integration: mcpServers.json parsing and toolset registry (M3).

pub mod config;
pub mod registry;

/// `mcp` 模块的分层错误（Backend Modularization Task 5）。
///
/// **`Display` 输出逐字节复现旧 `String`**：`parse_servers*` / `connect_servers`
/// 的错误经 `agent/events/runtime.rs:115` 的
/// `MCP 配置加载失败：{e}` 包装后成为 `ensure_runtime` 的 `Err`，最终落在
/// `agent/events/turn.rs:195` 的 `❌ agent 启动失败：{err}` part 文本上（用户
/// 在 TUI 里看到的就是这串）。冻结判据：
/// `src/agent/events/turn/tests.rs::error_text_startup_failure_is_byte_frozen`。
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// 读 `mcpServers.json` 失败。旧串：`{path}: 读取失败: {e}`。
    #[error("{path}: 读取失败: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },

    /// JSON 解析失败。旧串：`{path}: 无效 JSON: {e}`。
    #[error("{path}: 无效 JSON: {source}")]
    InvalidJson {
        path: String,
        source: serde_json::Error,
    },

    /// 顶层不是对象（含 `mcpServers` 包装值本身不是对象的情况）。
    /// 旧串：`{path}: 顶层必须是对象`。
    #[error("{path}: 顶层必须是对象")]
    RootNotObject { path: String },

    /// 某个条目不是对象。旧串：`{path}: 条目 {name} 必须是对象`。
    #[error("{path}: 条目 {name} 必须是对象")]
    EntryNotObject { path: String, name: String },

    /// stdio 条目缺 `command` 数组。
    /// 旧串：`{path}: 条目 {name}: stdio 需要 command 字符串数组`。
    #[error("{path}: 条目 {name}: stdio 需要 command 字符串数组")]
    StdioNeedsCommand { path: String, name: String },

    /// `command` 元素不是字符串。旧串：`{path}: 条目 {name}: command 元素必须是字符串`。
    #[error("{path}: 条目 {name}: command 元素必须是字符串")]
    CommandNotStrings { path: String, name: String },

    /// `command` 是空数组。旧串：`{path}: 条目 {name}: command 不能为空`。
    #[error("{path}: 条目 {name}: command 不能为空")]
    CommandEmpty { path: String, name: String },

    /// streamable_http 条目缺非空 `url`。
    /// 旧串：`{path}: 条目 {name}: streamable_http 需要非空 url`。
    #[error("{path}: 条目 {name}: streamable_http 需要非空 url")]
    HttpNeedsUrl { path: String, name: String },

    /// `transport` 取值不认识。旧串：`{path}: 条目 {name}: 未知 transport {other}`。
    #[error("{path}: 条目 {name}: 未知 transport {transport}")]
    UnknownTransport {
        path: String,
        name: String,
        transport: String,
    },

    /// 条目缺 `transport` 字段。旧串：`{path}: 条目 {name}: 缺 transport 字段`。
    #[error("{path}: 条目 {name}: 缺 transport 字段")]
    MissingTransport { path: String, name: String },

    /// 拉起 broker 子进程失败。旧串：`server {name}: 拉起子进程失败: {e}`。
    #[error("server {name}: 拉起子进程失败: {source}")]
    Spawn {
        name: String,
        source: std::io::Error,
    },

    /// MCP 握手/连接失败。旧串：`server {name}: 连接失败: {e}`。
    ///
    /// `rmcp` 的 `ClientInitializeError` 有 592 字节（变体里装着完整的
    /// JSON-RPC 消息），直接存进枚举会触发 `clippy::result_large_err` 与
    /// `large_enum_variant`。所以只存它的 `Display` 串：旧代码的
    /// `format!("server {}: 连接失败: {e}", ...)` 用的也正是 `Display`，
    /// 逐字节等价（`{e}` 插值调的就是 `Display::fmt`）。
    #[error("server {name}: 连接失败: {reason}")]
    Connect { name: String, reason: String },

    /// 取工具列表失败。旧串：`server {name}: 工具列表获取失败: {e}`。
    /// 同 `Connect`：存 `AdkError` 的 `Display` 串而不是结构体本身。
    #[error("server {name}: 工具列表获取失败: {reason}")]
    ToolList { name: String, reason: String },

    /// streamable_http 传输当前不可用（mcp-http feature 离线无法解析）。
    /// 旧串：`server {name}: streamable_http 传输当前不可用（...），请改用 stdio 配置同一 broker`。
    #[error(
        "server {name}: streamable_http 传输当前不可用（mcp-http feature 离线无法解析），请改用 stdio 配置同一 broker"
    )]
    HttpUnsupported { name: String },

    /// 跨 server 工具名重叠，拒绝启动。
    /// 旧串：`工具 [{tools}] 被多个 server 暴露（{servers}），已拒绝启动。同一 broker 只需配一个 transport。`
    #[error(
        "工具 [{tools}] 被多个 server 暴露（{servers}），已拒绝启动。同一 broker 只需配一个 transport。"
    )]
    Overlap { tools: String, servers: String },
}
