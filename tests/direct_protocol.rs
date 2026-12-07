//! End-to-end direct-protocol integration test (Task 10).
//!
//! Drives the real `trace32-agent --direct` binary through the NDJSON pipe:
//! hello handshake → server.connected → rest/rest_reply id correlation → bad
//! frame resilience → clean quit.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};

#[test]
fn handshake_bootstrap_and_quit() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_trace32-agent"))
        .arg("--direct")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());

    // hello handshake (IF-1).
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let hello: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(hello["kind"], "hello");
    assert_eq!(hello["version"], "2");

    // server.connected event follows (FR-8.2).
    let mut saw_connected = false;
    for _ in 0..5 {
        line.clear();
        out.read_line(&mut line).unwrap();
        let f: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        if f["kind"] == "event" && f["frame"]["payload"]["type"] == "server.connected" {
            saw_connected = true;
            break;
        }
    }
    assert!(saw_connected);

    // rest → rest_reply id correlation (IF-1).
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"kind":"rest","id":7,"method":"GET","path":"/config/providers","query":{},"body":{}})
    )
    .unwrap();
    loop {
        line.clear();
        out.read_line(&mut line).unwrap();
        let f: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        if f["kind"] == "rest_reply" {
            assert_eq!(f["id"], 7);
            assert_eq!(f["status"], 200);
            assert!(f["body"]["providers"].is_array());
            break;
        }
    }

    // Bad frame must not kill the backend; a valid rest frame after it still
    // gets a correlated 200 (FR-8.5).
    writeln!(stdin, "garbage not json").unwrap();
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"kind":"rest","id":8,"method":"GET","path":"/agent","query":{},"body":{}})
    )
    .unwrap();
    loop {
        line.clear();
        out.read_line(&mut line).unwrap();
        let f: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        if f["kind"] == "rest_reply" && f["id"] == 8 {
            assert_eq!(f["status"], 200);
            assert!(f["body"].is_array());
            break;
        }
    }

    // quit → clean exit 0.
    writeln!(stdin, "{{\"kind\":\"quit\"}}").unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn rest_requests_logged_to_stderr() {
    // Operators must be able to audit which endpoints the TUI actually called
    // via the stderr log (→ TRACE32_LOG_DIR/direct.log under the TUI). stderr
    // must not carry protocol frames.
    let mut child = Command::new(env!("CARGO_BIN_EXE_trace32-agent"))
        .arg("--direct")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut err = BufReader::new(child.stderr.take().unwrap());

    // Consume hello + server.connected.
    let mut line = String::new();
    for _ in 0..2 {
        line.clear();
        out.read_line(&mut line).unwrap();
    }

    writeln!(
        stdin,
        "{}",
        serde_json::json!({"kind":"rest","id":9,"method":"GET","path":"/config/providers","query":{},"body":{}})
    )
    .unwrap();
    loop {
        line.clear();
        out.read_line(&mut line).unwrap();
        let f: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        if f["kind"] == "rest_reply" && f["id"] == 9 {
            assert_eq!(f["status"], 200);
            break;
        }
    }

    // Drain stderr and expect the request line (child must exit first so the
    // pipe reaches EOF).
    writeln!(stdin, "{{\"kind\":\"quit\"}}").unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());
    let mut stderr_text = String::new();
    let _ = err.read_to_string(&mut stderr_text);

    assert!(
        stderr_text.contains("rest GET /config/providers"),
        "stderr should log the rest request, got: {stderr_text}"
    );
}

/// Session-create events must reach the TUI *before* the rest_reply for the
/// POST that caused them (the TUI buffers events arriving while it awaits a
/// fetch, then flushs them together; out-of-order events desync its message
/// list). This is the single-writer FIFO property the async frame loop must
/// keep (M3 plan Task 6, Review Focus 1).
#[test]
fn frame_order_events_before_reply() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_trace32-agent"))
        .arg("--direct")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());

    // consume hello + server.connected
    let mut line = String::new();
    for _ in 0..2 {
        line.clear();
        out.read_line(&mut line).unwrap();
    }

    writeln!(
        stdin,
        "{}",
        serde_json::json!({"kind":"rest","id":21,"method":"POST","path":"/session","query":{},"body":{"id":"ses_x"}})
    )
    .unwrap();

    let mut saw_created = false;
    let mut saw_updated = false;
    loop {
        line.clear();
        out.read_line(&mut line).unwrap();
        let f: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        if f["kind"] == "event" {
            let payload = &f["frame"]["payload"];
            if payload["type"] == "session.created" && payload["properties"]["sessionID"] == "ses_x"
            {
                saw_created = true;
            }
            if payload["type"] == "session.updated" && payload["properties"]["sessionID"] == "ses_x"
            {
                saw_updated = true;
            }
        }
        if f["kind"] == "rest_reply" && f["id"] == 21 {
            assert!(
                saw_created && saw_updated,
                "events must precede rest_reply: created={saw_created} updated={saw_updated}"
            );
            break;
        }
    }

    writeln!(stdin, "{{\"kind\":\"quit\"}}").unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());
}

/// Task 10 startup-failure contract: with a configured model but a broken
/// MCP server config, a prompt must still finish cleanly — ❌ placeholder
/// with error=true, assistant `time.completed`, `session.status idle` and
/// `session.idle` — and the process must exit 0 on quit (no leaked turn).
#[test]
fn startup_failure_closes_turn_cleanly() {
    let dir = std::env::temp_dir().join(format!("t32_srv_{}_{}", std::process::id(), line!()));
    std::fs::create_dir_all(&dir).unwrap();
    let servers = dir.join("mcpServers.json");
    // 合法 JSON、command 指向不存在的二进制 → ensure_runtime 的
    // connect_servers 必须快速失败。
    std::fs::write(
        &servers,
        r#"{"bad":{"transport":"stdio","command":["/nonexistent/t32-broker"]}}"#,
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_trace32-agent"))
        .arg("--direct")
        .env("TRACE32_MODEL", "probe")
        .env("T32_SERVERS", &servers)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());

    // consume hello + server.connected
    let mut line = String::new();
    for _ in 0..2 {
        line.clear();
        out.read_line(&mut line).unwrap();
    }

    writeln!(
        stdin,
        "{}",
        serde_json::json!({"kind":"rest","id":31,"method":"POST","path":"/session","query":{},"body":{"id":"ses_z"}})
    )
    .unwrap();
    loop {
        line.clear();
        out.read_line(&mut line).unwrap();
        let f: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        if f["kind"] == "rest_reply" && f["id"] == 31 {
            break;
        }
    }

    writeln!(
        stdin,
        "{}",
        serde_json::json!({"kind":"rest","id":32,"method":"POST","path":"/session/ses_z/message","query":{},"body":{"text":"hi"}})
    )
    .unwrap();
    // 回合是后台任务：等 ❌ 占位 + time.completed + idle 事件（行数护栏防挂死）。
    let mut saw_error_part = false;
    let mut saw_completed = false;
    let mut saw_status_idle = false;
    let mut saw_idle = false;
    let mut guard = 0;
    loop {
        line.clear();
        out.read_line(&mut line).unwrap();
        let f: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        if f["kind"] == "event" {
            let payload = &f["frame"]["payload"];
            match payload["type"].as_str() {
                Some("message.part.updated") => {
                    let part = &payload["properties"]["part"];
                    if part["text"].as_str().unwrap_or("").starts_with('❌')
                        && part["error"] == true
                    {
                        saw_error_part = true;
                    }
                }
                Some("message.updated") => {
                    let info = &payload["properties"]["info"];
                    if info["role"] == "assistant" && info["time"]["completed"].is_number() {
                        saw_completed = true;
                    }
                }
                Some("session.status") => {
                    if payload["properties"]["status"]["type"] == "idle" {
                        saw_status_idle = true;
                    }
                }
                Some("session.idle") => saw_idle = true,
                _ => {}
            }
        }
        if saw_error_part && saw_completed && saw_status_idle && saw_idle {
            break;
        }
        guard += 1;
        assert!(
            guard < 300,
            "回合收口超时: error={saw_error_part} completed={saw_completed} status={saw_status_idle} idle={saw_idle}"
        );
    }

    writeln!(stdin, "{{\"kind\":\"quit\"}}").unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_version_smoke() {
    let out = Command::new(env!("CARGO_BIN_EXE_trace32-cli"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("trace32-cli"));
}

#[test]
fn cli_one_smoke() {
    let out = Command::new(env!("CARGO_BIN_EXE_trace32-cli"))
        .args(["--one", "读一下 0x20000000"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("[m1] would run: 读一下 0x20000000"));
}
