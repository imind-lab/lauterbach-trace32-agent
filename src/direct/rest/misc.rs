//! Misc REST domain: path/project/config shell/experimental endpoints
//! (FR-7.2, IF-4).

use serde_json::{Value, json};

use crate::direct::shape::{AGENT_ID, MCP_SERVER_NAME, PROJECT_ID, directory};

/// `GET /path` — path info block used by the TUI.
pub fn path_info() -> (u16, Value) {
    let home = std::env::var("HOME").unwrap_or_default();
    (
        200,
        json!({
            "home": home,
            "state": format!("{home}/.local/state/opencode"),
            "config": format!("{home}/.config/opencode"),
            "worktree": directory(),
            "directory": directory(),
        }),
    )
}

/// `GET /project/current`.
pub fn project_current() -> (u16, Value) {
    (
        200,
        json!({
            "id": PROJECT_ID,
            "name": "trace32-agent",
            "worktree": directory(),
            "vcs": { "branch": "main" },
        }),
    )
}

/// `GET /config` — config shell (IF-4).
pub fn config_root() -> (u16, Value) {
    (
        200,
        json!({
            "theme": "opencode",
            "model": concat!("t32/", "trace32"),
            "agent": { AGENT_ID: { "mode": "primary" } },
            "keybinds": {},
            "mcp": {},
            "autoupdate": false,
            "share": "disabled",
        }),
    )
}

/// `GET /mcp` — MCP server status map. M1 has no live broker connection, so
/// report `unknown` truthfully rather than faking `connected`.
pub fn mcp_list() -> (u16, Value) {
    (200, json!({ MCP_SERVER_NAME: { "status": "unknown" } }))
}

/// `GET /experimental/capabilities`.
pub fn capabilities() -> (u16, Value) {
    (200, json!({ "features": {}, "experimental": {} }))
}

/// `GET /experimental/console`.
pub fn experimental_console() -> (u16, Value) {
    (
        200,
        json!({ "consoleManagedProviders": [], "switchableOrgCount": 0 }),
    )
}
