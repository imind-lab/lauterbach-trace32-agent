//! Provider / model / agent domain (FR-7.2, IF-4).
//!
//! M3: provider/model routes are config-driven. The virtual provider id/label,
//! the model id and the api url come from `Core.settings` (`TRACE32_MODEL*`,
//! `TRACE32_OPENAI_BASE_URL`); with no model configured the provider list is
//! empty (a legal shape that keeps the model dialog alive, per REST red lines).

use serde_json::{Value, json};

use crate::direct::shape::{AGENT_ID, MODEL_ID, PROVIDER_ID};

use super::Core;

/// v1 Model object (`Provider.models[modelID]`, IF-4).
fn make_model_v1(model_id: &str, provider_id: &str, url: &str) -> Value {
    json!({
        "id": model_id,
        "providerID": provider_id,
        "api": { "id": model_id, "url": url, "npm": "@ai-sdk/openai-compatible" },
        "name": model_id,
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

/// v1 Provider built from settings.
fn make_provider_v1(model_id: &str, provider_id: &str, url: &str) -> Value {
    json!({
        "id": provider_id,
        "name": provider_id,
        "source": "config",
        "env": [],
        "options": {},
        "models": { model_id: make_model_v1(model_id, provider_id, url) },
    })
}

/// Elements taken from settings for the provider/model routes.
struct ModelConfig<'a> {
    model_id: &'a str,
    provider_id: &'a str,
    url: &'a str,
}

impl<'a> ModelConfig<'a> {
    fn from(core: &'a Core) -> Self {
        Self {
            model_id: core.settings.model.as_deref().unwrap_or(""),
            provider_id: &core.settings.model_provider,
            url: &core.settings.openai_base_url,
        }
    }

    fn configured(&self) -> bool {
        !self.model_id.is_empty()
    }
}

/// v1 Agent (element of `GET /agent`). Kept on the virtual t32 constants —
/// the agent route is out of scope for M3's config-driven decision.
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
pub fn config_providers(core: &Core) -> (u16, Value) {
    let cfg = ModelConfig::from(core);
    let providers = if cfg.configured() {
        json!([make_provider_v1(cfg.model_id, cfg.provider_id, cfg.url)])
    } else {
        json!([])
    };
    let default = if cfg.configured() {
        json!({ cfg.provider_id: cfg.model_id })
    } else {
        json!({})
    };
    (200, json!({ "providers": providers, "default": default }))
}

/// `GET /provider` — connect dialog data source. M1/M3 have no real providers.
pub fn provider_root(core: &Core) -> (u16, Value) {
    let cfg = ModelConfig::from(core);
    let default = if cfg.configured() {
        json!({ cfg.provider_id: cfg.model_id })
    } else {
        json!({})
    };
    (
        200,
        json!({ "all": [], "default": default, "connected": [] }),
    )
}

/// `GET /model` — v2-style envelope carrying the configured model.
pub fn model_list(core: &Core) -> (u16, Value) {
    let cfg = ModelConfig::from(core);
    let data = if cfg.configured() {
        json!([make_model_v1(cfg.model_id, cfg.provider_id, cfg.url)])
    } else {
        json!([])
    };
    let envelope = json!({
        "location": { "directory": crate::direct::shape::directory() },
        "data": data,
    });
    (200, envelope)
}

/// `GET /model/default` — v2-style envelope carrying the configured model.
pub fn model_default(core: &Core) -> (u16, Value) {
    let cfg = ModelConfig::from(core);
    let data = if cfg.configured() {
        make_model_v1(cfg.model_id, cfg.provider_id, cfg.url)
    } else {
        Value::Null
    };
    let envelope = json!({
        "location": { "directory": crate::direct::shape::directory() },
        "data": data,
    });
    (200, envelope)
}

/// `GET /agent` — flat v1 agent array.
pub fn agent_list() -> (u16, Value) {
    (200, json!([make_agent_v1()]))
}
