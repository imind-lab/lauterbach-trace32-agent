//! 源码行数上限门禁（Backend Modularization Task 4）。
//!
//! 验收标准里那条「没有源文件超过 500 行」在这里变成机器可校验的断言：遍历
//! `src/` 下每个 `.rs`，行数必须 < `MAX_LINES`。测试代码计入行数——所以拆
//! 分的办法是把 `#[cfg(test)] mod tests` 跟着被测代码一起搬，而不是留在这儿
//! 当口头约定。
//!
//! 计数与 `wc -l` 一致：行以 `\n` 结尾才计一行（末行无换行符则不计），与
//! `tests/` 里其它冻结断言用同一种朴素计数，免得两处口径分叉。
//!
//! 阈值只许放宽需有理由，且必须同时改这条常量与本文件文档；超出就拆分。

use std::fs;
use std::path::{Path, PathBuf};

/// 单文件行数上限（不含本行）。任何 `src/**/*.rs` 超过它就红。
const MAX_LINES: usize = 500;

/// 收集 `root` 下所有 `.rs`（递归），返回 `(相对路径, 行数)`，按路径排序。
fn rust_files(root: &Path) -> Vec<(PathBuf, usize)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
        for entry in entries {
            let path = entry
                .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
                .path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text =
                    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                // 与 `wc -l` 同口径：只有以 '\n' 结尾的行才算一行。
                let lines = text.bytes().filter(|b| *b == b'\n').count();
                out.push((path, lines));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn no_src_file_exceeds_500_lines() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    assert!(root.is_dir(), "{} 不存在", root.display());

    let files = rust_files(&root);
    assert!(!files.is_empty(), "{} 下没有 .rs 文件？", root.display());

    let offenders: Vec<String> = files
        .iter()
        .filter(|(_, n)| *n >= MAX_LINES)
        .map(|(p, n)| {
            format!(
                "{}: {n} 行",
                p.strip_prefix(root.parent().unwrap())
                    .unwrap_or(p)
                    .display()
            )
        })
        .collect();
    assert!(
        offenders.is_empty(),
        "以下源文件行数 ≥ {MAX_LINES}（拆分它们，测试模块随被测代码走）：\n{}",
        offenders.join("\n")
    );
}

#[test]
fn size_test_sees_a_real_offender_when_one_exists() {
    // 自证：收集逻辑真的看到了 src/ 的内容，而不是遍历到一个空目录后「全绿」。
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let files = rust_files(&root);
    let total: usize = files.iter().map(|(_, n)| n).sum();
    assert!(
        files.len() > 10,
        "src/ 只有 {} 个 .rs？遍历失效",
        files.len()
    );
    assert!(total > 5_000, "src/ 共 {total} 行？计数失效");
    // 最大的文件必须能被指认出来（拆分前的红来自这里）。
    assert!(
        files.iter().any(|(_, n)| *n > 300),
        "src/ 里没有超过 300 行的文件，遍历可能漏了"
    );
}
