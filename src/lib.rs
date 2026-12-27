//! trace32-agent — direct backend skeleton.

/// adk-rust facade (crate lib name is `adk_rust`; re-exported under `adk` so
/// module paths match the plan, e.g. `adk::tool::ToolPolicy`). M3 wiring.
pub use adk_rust as adk;

pub mod agent;
pub mod config;
pub mod config_json;
pub mod direct;
pub mod mcp;
pub mod safety;
