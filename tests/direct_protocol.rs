//! End-to-end direct-protocol integration test (Task 10).
//!
//! Drives the real `trace32-agent --direct` binary through the NDJSON pipe:
//! hello handshake → server.connected → rest/rest_reply id correlation → bad
//! frame resilience → clean quit.

use std::io::{BufRead, BufReader, Write};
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
