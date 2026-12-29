//! REST dispatch and v1 shape (FR-7, IF-4, IF-9).
//!
//! Handlers take `(&Arc<Core>, params, query, body)` but dispatch is
//! segment-based (no regex): the path is split on `/`, empty segments dropped,
//! then matched against a static arm table. Unmatched routes return `404` with
//! an `error` string — never a `200` empty body (FR-7.3).
//!
//! M3 Task 6: `Core` is now shared (Arc) across the stdin pump and spawned
//! turn tasks. Event emission goes through one `mpsc` channel (`Core::publish`
//! → `tx.try_send` of the full wire frame); `rest_reply` frames use the same
//! channel, so a single FIFO guarantees events land before the reply that
//! caused them. std Mutexes guard the tables with short critical sections —
//! never held across an await.
//!
//! Backend Modularization Task 2: `Core` 的定义与五个能力视图搬到了 `state`
//! （字段全部私有，跨模块访问必须走视图 trait）。
//!
//! Backend Modularization Task 4: 本文件只剩模块声明与 re-export。路由元数据与
//! 分派在 `router`，config.json 写入路径在 `write`，provider/auth/model 读侧在
//! `providers`，`Core` 在 `state`，共享测试夹具在 `testkit`。**公开路径不变** ——
//! `crate::direct::rest::Core`、`crate::direct::rest::handle_rest` 等调用点一行
//! 都没改。

pub mod misc;
pub mod permission;
pub mod providers;
pub mod router;
pub mod sessions;
pub mod state;
pub mod write;

#[cfg(test)]
pub mod testkit;

pub use router::{Contract, ROUTES, Route, handle_rest};
pub use state::{AgentSlot, Approvals, Core, Events, RuntimeCache, SessionStore, SettingsView};
pub use write::{
    auth_remove, auth_set, default_model_if_unconfigured, persist_default_if_unconfigured,
    provider_model_add,
};
