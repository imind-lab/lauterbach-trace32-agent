//! HITL approval handler (M3 Task 8): bridges adk tool confirmations to the
//! TUI via `permission.asked` / `permission.replied` events, with the reply
//! landing on a oneshot the TUI fills through REST.
//!
//! Backend Modularization Task 4（源码行数门禁）：回执同义词表与 standing key
//! 在 [`reply`]，handler 本体在 [`handler`]，测试在 [`tests`]。
//! **公开路径不变** —— `crate::safety::hitl::{Reply, parse_reply}`
//! （`direct/rest/permission.rs`）与 `crate::safety::hitl::HitlHandler`
//! （`agent/mod.rs`、`agent/events/runtime.rs`）照旧可寻，调用点一行都没改。

mod handler;
mod reply;

pub use handler::HitlHandler;
pub use reply::{Reply, parse_reply, standing_key};

#[cfg(test)]
mod tests;
