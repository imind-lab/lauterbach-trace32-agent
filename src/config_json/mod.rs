//! 用户级 `~/.trace32-agent/config.json` 的读写与解析
//! （Backend Modularization Task 4：从单文件 `config_json.rs` 拆成两半）。
//!
//! - `write` —— 落盘侧：`load` / `write`（原子写盘：写**唯一**暂存名 →
//!   fsync → rename，失败时绝不删目标；整条 load-modify-write 在一把进程内
//!   互斥下串行，边界见 `write::WRITE_LOCK` 的文档）、
//!   `save_provider_api_key` / `save_provider_models` /
//!   `remove_provider_api_key` / `set_default_model` /
//!   `ensure_model_level_defaults`；
//! - `parse` —— 解析侧：`ModelSettings` 与 `model_settings_from_config` /
//!   `mcp_servers_from_config`（opencode 风格 JSON → 结构化设置）。
//!
//! **公开路径不变**：`crate::config_json::load_config_json` 等调用点一行都没改。

pub mod parse;
pub mod write;

pub use parse::{
    ConfigMcpEntry, ModelSettings, mcp_servers_from_config, model_settings_from_config,
};
pub use write::{
    Error, config_json_path, ensure_model_level_defaults, load_config_json,
    remove_provider_api_key, save_provider_api_key, save_provider_models, set_default_model,
    write_config_json,
};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_f10;
