//! trace32-agent entrypoint (FR-9).
//!
//! `--direct` runs the NDJSON direct backend (spawned by the TUI). The default
//! mode is the launcher: it verifies prerequisites, injects the direct-backend
//! environment, then spawns `bun src/index.ts attach http://t32.direct` inside
//! the agent-tui frontend (`tui/agent-tui`, git submodule pinned to tag v0.1.1)
//! and waits for it.

use std::path::Path;
use std::process::Command;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--direct") {
        let rt = tokio::runtime::Runtime::new().expect("failed to start tokio runtime");
        std::process::exit(rt.block_on(trace32_agent::direct::server::run_server()));
    }
    match launch() {
        Ok(code) => std::process::exit(code),
        Err(msg) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
    }
}

fn guidance(opencode_dir: &Path) -> String {
    format!(
        "无法启动 TUI：缺前端依赖（{}）。\n\
         1) 若 tui/agent-tui 不存在：先 `git submodule update --init` 拉取 agent-tui（tag v0.1.1）；\n\
         2) 在仓库根目录执行 `bun install`（需要 bun，见 https://bun.sh）；\n\
         3) 安装后重新运行 `trace32-agent`。",
        opencode_dir.display()
    )
}

fn launch() -> Result<i32, String> {
    let cwd = std::env::current_dir().map_err(|e| format!("无法确定当前目录: {e}"))?;
    let tui_root = cwd.join("tui/agent-tui");
    let opencode_dir = tui_root.join("packages/opencode");
    if !opencode_dir.is_dir() {
        return Err(guidance(&opencode_dir));
    }
    if !cwd.join("node_modules").is_dir() {
        return Err(guidance(&opencode_dir));
    }
    // bun must be on PATH.
    let bun_ok = Command::new("bun")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !bun_ok {
        return Err(
            "未找到 bun 可执行文件（需要 bun 1.4.4 运行 agent-tui 前端，见 https://bun.sh）。"
                .into(),
        );
    }

    let self_exe = std::env::current_exe().map_err(|e| format!("无法定位自身可执行文件: {e}"))?;
    let log_dir = cwd.join(".trace32").join("logs");
    let _ = std::fs::create_dir_all(&log_dir);

    let status = Command::new("bun")
        .args(["src/index.ts", "attach", "http://t32.direct"])
        .current_dir(&opencode_dir)
        .env("T32_DIRECT_BACKEND", "1")
        .env("T32_BACKEND_BIN", &self_exe)
        .env("T32_DIRECT_CWD", &cwd)
        .env("TRACE32_LOG_DIR", &log_dir)
        .status()
        .map_err(|e| format!("启动 bun TUI 失败: {e}"))?;
    Ok(status.code().unwrap_or(1))
}
