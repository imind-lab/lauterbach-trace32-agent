//! `Core` 的共享状态与五个能力视图（Backend Modularization Task 2）。
//!
//! **为什么要有这五个 trait**：`Core` 原先有 14 个 `pub` 裸锁字段，任何模块
//! 拿到 `&Arc<Core>` 就能 `.lock().unwrap()` 摸到任何状态 —— 模块边界只存在于
//! 注释里。现在字段全部私有，跨模块访问必须走视图 trait，编译器成为边界的
//! 执行者：`HitlHandler` 拿到 `Arc<dyn Approvals>` 时，它**无法**改会话或读
//! 设置（不是「约定不要改」，是写不出来）。
//!
//! **视图怎么切**：粒度判据（只按「哪个消费者需要哪项能力」切，不按字段分组）、
//! 方法名一律动词短语、方法集刻意不多给一个 —— 见 [`views`]。
//!
//! 行为保持：所有 impl 只是把原 `core.<field>.lock().unwrap().<op>()` 原样搬进
//! trait 方法，锁的类型、临界区长度、加锁顺序（sessions → messages）都不变。
//! 少数方法收闭包（`session_update` 等）是为了把「读旧值 → 判断 → 改」留在
//! 同一把锁里，拆开会让判断落到锁外 —— 见 [`impls`]。
//!
//! 源码行数门禁（`tests/source_size.rs`）拆分：trait 声明在 [`views`]，impl 在
//! [`impls`]，本文件只剩 `Core` 的字段、构造与 re-export。**公开路径不变** ——
//! `crate::direct::rest::state::Core`、`crate::direct::rest::{AgentSlot,
//! Approvals, Core, Events, RuntimeCache, SessionStore, SettingsView}` 全部照旧
//! 可寻（`rest/mod.rs` 的 `pub use` 一行都没改），调用点无需改动。

mod events;
mod impls;
mod views;

pub use views::{AgentSlot, Approvals, Events, RuntimeCache, SessionStore, SettingsView};

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, RwLock};

use serde_json::Value;

use tokio_util::sync::CancellationToken;

use crate::config::Config;

/// Shared in-memory backend state (M1: no persistence; M3: settings-driven
/// agent). `parts` is the M3 part table (Task 7/10 populate it; no disk
/// persistence in M3) — keyed by message id, each message owning an
/// inner `Arc<Mutex<Vec>>` cell so a `PartStream` can hold it by handle.
/// `tx` carries every wire frame the pump writes. `agents` caches one
/// `AgentRuntime` per sid; `running` tracks the in-flight turn per sid with
/// its cancellation token (both Task 10).
///
/// 字段全部私有：跨模块访问走 [`views`] 的五个 trait，实现在 [`impls`]。
pub struct Core {
    settings: RwLock<Config>,
    sessions: Mutex<BTreeMap<String, Value>>,
    messages: Mutex<BTreeMap<String, Vec<Value>>>,
    parts: Mutex<BTreeMap<String, Arc<Mutex<Vec<Value>>>>>,
    tx: tokio::sync::mpsc::Sender<Value>,
    /// Pending HITL approvals: rid → oneshot the TUI reply lands on (Task 8).
    pending_perm: Mutex<HashMap<String, tokio::sync::oneshot::Sender<String>>>,
    /// rid → the `permission.asked` payload (for the reply envelope/list).
    pending_perm_meta: Mutex<HashMap<String, Value>>,
    /// Per-session standing "always" rules: sid → the `tool + canonical args`
    /// keys the user clicked "always" on. Scoped per session so one session's
    /// approval never releases another's (CLAUDE.md's approval semantics are
    /// per-session, and a key of the bare tool name released *every* argument
    /// set process-wide).
    always_allowed: Mutex<BTreeMap<String, BTreeSet<String>>>,
    /// Per-session same-turn dedupe: sid → the (tool + canonical args) keys the
    /// user has already been asked about this turn. Cleared by `begin_turn`.
    turn_perm: Mutex<BTreeMap<String, BTreeSet<String>>>,
    /// Lazily assembled agent runtimes, cached per session (Task 10).
    agents: Mutex<BTreeMap<String, Arc<crate::agent::AgentRuntime>>>,
    /// Per-session **root** cancellation tokens (F2). adk snapshots
    /// `RunnerConfig::cancellation_token` at build time, so handing it a
    /// per-turn token means a cached runtime keeps turn 1's token forever and
    /// every later turn's cancel is a no-op adk never sees. The root lives as
    /// long as the session and is never cancelled itself; adk derives a child
    /// per run and `Runner::interrupt` cancels that child.
    agent_roots: Mutex<BTreeMap<String, CancellationToken>>,
    /// In-flight turns: sid → cancellation token (Task 10).
    running: Mutex<BTreeMap<String, CancellationToken>>,
}

impl Core {
    pub fn new(settings: Config, tx: tokio::sync::mpsc::Sender<Value>) -> Self {
        Self {
            pending_perm: Mutex::new(HashMap::new()),
            pending_perm_meta: Mutex::new(HashMap::new()),
            always_allowed: Mutex::new(BTreeMap::new()),
            turn_perm: Mutex::new(BTreeMap::new()),
            settings: RwLock::new(settings),
            sessions: Mutex::new(BTreeMap::new()),
            messages: Mutex::new(BTreeMap::new()),
            parts: Mutex::new(BTreeMap::new()),
            agents: Mutex::new(BTreeMap::new()),
            agent_roots: Mutex::new(BTreeMap::new()),
            running: Mutex::new(BTreeMap::new()),
            tx,
        }
    }
}

// 这里没有 `mod tests`：`Core` 的五个视图没有自己的单元测试（拆前也没有）。
// 它们的断言本来就在消费者那边 —— 审批表走 `rest/permission.rs` 与
// `safety/hitl.rs` 的测试，会话/消息/part 走 `rest/sessions/tests.rs`，
// runtime 缓存走 `agent/events/runtime/tests.rs`。所以「测试模块随被测代码走」
// 在这份文件上意味着：不新造一层测试，也不把那些断言搬过来。
//
// **唯一的例外是 `publish` 的背压语义（F6）**：那条性质只在「队列被填满」时才
// 可观察，而其余测试用的通道容量都是 1024、发几条帧，永远碰不到背压。断言住在
// `state/events_tests.rs`，由本文件挂进来。
#[cfg(test)]
mod events_tests;
