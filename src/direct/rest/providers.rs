//! Provider / model / agent domain (FR-7.2, IF-4).
//!
//! M1 uses a single virtual provider (`t32`) whose single model is `trace32`.
//! There are no real configured providers yet (config integration is M2+), so
//! the `real` provider list is empty and only the virtual entry is served.

use serde_json::{Value, json};

use crate::direct::shape::{AGENT_ID, MODEL_ID, PROVIDER_DISPLAY_NAME, PROVIDER_ID};

/// v1 Model object (`Provider.models[modelID]`, IF-4).
fn make_model_v1() -> Value {
    json!({
        "id": MODEL_ID,
        "providerID": PROVIDER_ID,
        "api": { "id": MODEL_ID, "url": "", "npm": "@ai-sdk/openai-compatible" },
        "name": MODEL_ID,
        "family": "t32",
        "capabilities": {
            "temperature": false,
            "reasoning": false,
            "attachment": false,
            "toolcall": true,
            "input": { "text": true, "audio": false, "image": false, "video": false, "pdf": false },
            "output": { "text": true, "audio": false, "image": false, "video": false, "pdf": false },
            "interleaved": false,
        },
        "cost": { "input": 0, "output": 0, "cache": { "read": 0, "write": 0 } },
        "limit": { "context": 128000, "output": 8192 },
        "status": "active",
        "options": {},
        "headers": {},
        "release_date": "2025-01-01",
    })
}

/// v1 Provider (virtual `t32`).
fn make_provider_v1() -> Value {
    json!({
        "id": PROVIDER_ID,
        "name": PROVIDER_DISPLAY_NAME,
        "source": "config",
        "env": [],
        "options": {},
        "models": { MODEL_ID: make_model_v1() },
    })
}

/// v1 Agent (element of `GET /agent`).
fn make_agent_v1() -> Value {
    json!({
        "name": AGENT_ID,
        "description": "TRACE32 调试智能体",
        "mode": "primary",
        "hidden": false,
        "native": true,
        "model": { "providerID": PROVIDER_ID, "modelID": MODEL_ID },
        "permission": [],
        "options": {},
        "prompt": "你是 TRACE32 调试智能体",
    })
}

/// `GET /config/providers` — models dialog data source.
pub fn config_providers() -> (u16, Value) {
    (
        200,
        json!({
            "providers": [make_provider_v1()],
            "default": { PROVIDER_ID: MODEL_ID },
        }),
    )
}

/// `GET /provider` — connect dialog data source. M1 has no real providers.
pub fn provider_root() -> (u16, Value) {
    (
        200,
        json!({
            "all": [],
            "default": { PROVIDER_ID: MODEL_ID },
            "connected": [],
        }),
    )
}

/// `GET /model` — v2-style envelope carrying the single model.
pub fn model_list() -> (u16, Value) {
    let envelope = json!({
        "location": { "directory": crate::direct::shape::directory() },
        "data": [make_model_v1()],
    });
    (200, envelope)
}

/// `GET /model/default` — v2-style envelope carrying the single model.
pub fn model_default() -> (u16, Value) {
    let envelope = json!({
        "location": { "directory": crate::direct::shape::directory() },
        "data": make_model_v1(),
    });
    (200, envelope)
}

/// `GET /agent` — flat v1 agent array.
pub fn agent_list() -> (u16, Value) {
    (200, json!([make_agent_v1()]))
}
