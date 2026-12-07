//! Session and event data shapes (FR-6, IF-3, IF-8).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

// IF-3 constants.
pub const PROVIDER_ID: &str = "t32";
pub const MODEL_ID: &str = "trace32";
pub const AGENT_ID: &str = "trace32";
pub const PROJECT_ID: &str = "t32proj";
pub const VERSION: &str = "1.19.5";
pub const PROVIDER_DISPLAY_NAME: &str = "sudo";
pub const MCP_SERVER_NAME: &str = "lauterbach-trace32-mcp";

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Current working directory with backslashes normalized to `/`.
pub fn directory() -> String {
    std::env::current_dir()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
}

/// Generate a strictly-increasing id: `<prefix>_<17 digits>`.
///
/// Backed by an `AtomicU64` seeded from the millisecond clock; ties/collisions
/// resolve to `previous + 1`, guaranteeing monotonic (lexicographic == numeric)
/// ordering within the process.
pub fn new_id(prefix: &str) -> String {
    let now = now_ms();
    let val = loop {
        let cur = ID_COUNTER.load(Ordering::SeqCst);
        let next = if now > cur { now } else { cur + 1 };
        match ID_COUNTER.compare_exchange(cur, next, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break next,
            Err(_) => continue,
        }
    };
    format!("{prefix}_{val:017}")
}

/// Wrap an event payload in the v1 subscription frame shape.
pub fn legacy_frame(etype: &str, data: Value) -> Value {
    json!({
        "payload": {
            "id": new_id("evt"),
            "type": etype,
            "properties": data,
        }
    })
}

fn slug_for(id: &str) -> String {
    let tail = if id.len() > 8 {
        &id[id.len() - 8..]
    } else {
        id
    };
    format!("t32-{tail}")
}

/// Build a Session object (IF-8).
pub fn make_session(id: Option<&str>, title: Option<&str>) -> Value {
    let id = match id {
        Some(v) => v.to_string(),
        None => new_id("ses"),
    };
    let now = now_ms();
    json!({
        "id": id,
        "slug": slug_for(&id),
        "projectID": PROJECT_ID,
        "directory": directory(),
        "path": "",
        "title": title.unwrap_or(""),
        "agent": AGENT_ID,
        "model": { "providerID": PROVIDER_ID, "modelID": MODEL_ID },
        "version": VERSION,
        "cost": 0,
        "tokens": {
            "input": 0,
            "output": 0,
            "reasoning": 0,
            "cache": { "read": 0, "write": 0 },
        },
        "time": { "created": now, "updated": now },
    })
}

/// Enrich a message with v1 fields per role (FR-6.4).
pub fn v1_message_info(msg: &Value) -> Value {
    let mut out = msg.as_object().cloned().unwrap_or_default();
    let now = now_ms();
    let role = out.get("role").and_then(|v| v.as_str()).unwrap_or("");
    match role {
        "user" => {
            out.entry("agent").or_insert(json!(AGENT_ID));
            out.entry("model").or_insert(json!({
                "providerID": PROVIDER_ID,
                "modelID": MODEL_ID,
            }));
            let time = out
                .entry("time")
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(t) = time.as_object_mut() {
                t.entry("completed").or_insert(json!(now));
            }
        }
        "assistant" => {
            let defaults: [(&str, Value); 8] = [
                ("parentID", json!("")),
                ("modelID", json!(MODEL_ID)),
                ("providerID", json!(PROVIDER_ID)),
                ("mode", json!("primary")),
                ("agent", json!(AGENT_ID)),
                ("path", json!("")),
                ("cost", json!(0)),
                (
                    "tokens",
                    json!({
                        "input": 0,
                        "output": 0,
                        "reasoning": 0,
                        "cache": { "read": 0, "write": 0 },
                    }),
                ),
            ];
            for (k, v) in defaults {
                out.entry(k).or_insert(v);
            }
        }
        _ => {}
    }
    Value::Object(out)
}

/// Wrap a payload in the `{location, data}` envelope.
pub fn envelope(data: Value) -> Value {
    json!({
        "location": { "directory": directory() },
        "data": data,
    })
}

/// Default model selection.
pub fn default_selection() -> Value {
    json!({ PROVIDER_ID: MODEL_ID })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_monotonic() {
        let a = new_id("ses");
        let b = new_id("ses");
        assert!(a < b, "ids must be strictly increasing: {a} < {b}");
        assert!(a.starts_with("ses_"));
    }

    #[test]
    fn session_shape() {
        let s = make_session(Some("ses_1"), Some("标题"));
        assert_eq!(s["id"], "ses_1");
        assert_eq!(s["projectID"], "t32proj");
        assert_eq!(s["agent"], "trace32");
        assert_eq!(s["model"]["providerID"], "t32");
        assert_eq!(s["tokens"]["cache"]["read"], 0);
        assert_eq!(s["slug"], "t32-ses_1"); // slug = "t32-" + last 8 chars of id
    }

    #[test]
    fn legacy_frame_shape() {
        let f = legacy_frame("server.connected", serde_json::json!({}));
        assert_eq!(f["payload"]["type"], "server.connected");
        assert!(f["payload"]["properties"].is_object());
        assert!(f["payload"]["id"].is_string());
    }
}
