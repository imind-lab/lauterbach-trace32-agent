//! v1 message part modeling (M3 Task 7): translate adk event streams into
//! opencode v1 message parts without changing the UI-facing shapes.
//!
//! Semantics: PartStream / ToolPairing / pure functions with the
//! merge, placeholder and output-block rules pinned by the tests below.
//!
//! Part-stream rules: adjacent same-type text/reasoning blocks merge into one
//! part (fewer TUI rendering jitters); type switches close the previous block
//! first (adds `time.end`); output blocks (text starting with ```) never
//! merge; tool parts break the current block; the placeholder part is removed
//! and re-published as `text:""/ignored` when the first real content arrives.
//! Out-of-band IDs come from `shape::new_id`, which is strictly increasing, so
//! an emitted tool-output part naturally falls between its tool part and the
//! next part.
//!
//! Backend Modularization Task 4: 本文件只剩模块声明与 re-export。纯函数在
//! `text`，tool part 状态机在 `state`，`PartStream` 在 `part_stream`，
//! `ToolPairing` 在 `tool_pairing`。**公开路径不变** ——
//! `crate::direct::translate::PartStream` 等调用点一行都没改。

pub mod part_stream;
pub mod state;
pub mod text;
pub mod tool_pairing;

pub use part_stream::{PartStream, Publish};
pub use state::{finished_state, tool_state_running};
pub use text::{clean_output, fence_for, tool_input};
pub use tool_pairing::ToolPairing;

#[cfg(test)]
mod tests;
