//! adk 事件流 → opencode v1 part 的翻译，加上回合的 runtime 装配与回合编排
//! （Backend Modularization Task 4：从 `agent/events.rs` + `agent/turn.rs` 拆成
//! 五个模块）。
//!
//! - `shape` —— adk `Part` → v1 part 的纯转换 + `diff_parts` / `route_parts`
//!   （partial 直喂、terminal 差分）；
//! - `consume` —— 把差分出的 material 喂进 `PartStream`；
//! - `placeholder` —— 占位 part 的改写与发布；
//! - `runtime` —— 懒装配 `ensure_runtime` 与 adk 会话 get-or-create；
//! - `turn` —— `TurnRuntime` 接缝与 `run_turn` 编排（Task 3 建的，此处移入）。
//!
//! **公开路径不变**：`crate::agent::events::part_to_v1`、`::TurnRuntime`、
//! `::run_turn` 等调用点一行都没改（`crate::agent::turn::*` 改为
//! `crate::agent::events::*`，只有两处调用点）。

pub mod consume;
pub mod placeholder;
pub mod publish;
pub mod runtime;
pub mod shape;
pub mod turn;

pub use consume::consume_event;
pub use placeholder::placeholder_become;
pub use runtime::{ensure_adk_session, ensure_runtime};
pub use shape::{Diff, DiffState, diff_parts, part_to_v1, route_parts};
pub use turn::{AgentRuntimeSeam, TURN_USER_ID, TurnRuntime, TurnStream, run_turn};

#[cfg(test)]
mod tests;
