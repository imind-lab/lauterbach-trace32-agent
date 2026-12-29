//! F10：`config.json` 原子写盘的**并发**与**失败**路径测试。
//!
//! 从 `tests.rs` 拆出来（500 行门禁），断言逐字不变。
//!
//! 钉的都是**用户数据不丢**（`~/.trace32-agent/config.json` 里是 provider key、
//! 模型默认、MCP 配置）。`tests.rs` 里的既有覆盖只断言 happy path 的 `.tmp`
//! 被清理，一条都没碰并发与失败路径 —— 这三条全是新的。
//!
//! 跨平台注意：POSIX 上 `rename` 覆盖已存在文件，Windows 上
//! `ERROR_ALREADY_EXISTS`。测试**不能**断言「目标已存在 → rename 必失败」——
//! 那个前提在 Linux 上不成立。所以失败注入的手段是**把 `config.json` 换成
//! 目录**：`rename(file → dir)` 在两个平台都必败，且必败发生在**替换之前**。
//! 旧实现第一步是 `remove_file(&path)`（删目标），于是它报的是 `remove ...`；
//! 新实现报 `rename ...` 且目标一个字节没动。

use std::path::Path;

use serde_json::{Value, json};

use crate::config_json::write::*;
use serde_json::Map;

use super::tests::tmp_home_shared as tmp_home;

/// 列出 `home/.trace32-agent/` 下除 `config.json` 以外的条目名。
fn strays(home: &Path) -> Vec<String> {
    std::fs::read_dir(home.join(".trace32-agent"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "config.json")
        .collect()
}

/// F10(a)：8 个线程同时 `save_provider_api_key`，各自改**不同的** provider 段。
///
/// 改前每个写者都经**同一个** `config.json.tmp` 暂存：`fs::write` 之间交错，
/// 后 rename 上去的那份是撕裂/过期的快照，其余 7 个段随之下一次写盘消失。
/// 改后每次写有唯一暂存名 + 进程内互斥串行化，落盘必须能看到全部 8 段。
///
/// 断言「8 段都在」而不是「某个特定段的值」：并发下谁最后写由调度决定，
/// 但**一段都不能少**是确定的。
#[test]
fn concurrent_writers_do_not_revert_each_other() {
    let home = tmp_home("f10-concurrent");
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let home = home.clone();
            std::thread::spawn(move || {
                let key = format!("sk-{i}");
                save_provider_api_key(&home, &format!("p{i}"), &key, None)
                    .map_err(|e| e.to_string())
            })
        })
        .collect();
    let mut errs = Vec::new();
    for h in handles {
        if let Err(e) = h.join().unwrap() {
            errs.push(e);
        }
    }
    assert!(errs.is_empty(), "并发写不应有失败：{errs:?}");

    let cfg = load_config_json(&home);
    let providers = cfg
        .get("provider")
        .and_then(Value::as_object)
        .unwrap_or_else(|| panic!("provider 段丢失，实际内容 = {cfg:?}"));
    for i in 0..8 {
        let pid = format!("p{i}");
        let got = providers
            .get(&pid)
            .unwrap_or_else(|| panic!("{pid} 段被并发写者吞掉了，剩 {providers:#?}"));
        assert_eq!(
            got["options"]["apiKey"],
            json!(format!("sk-{i}")),
            "{pid} 的 key 不对"
        );
    }
    assert_eq!(providers.len(), 8, "段数不对：{providers:#?}");
    // 失败/中断的写者不留暂存垃圾。
    assert!(
        strays(&home).is_empty(),
        "并发写后残留暂存文件：{:?}",
        strays(&home)
    );
}

/// F10(b)：`rename` 失败时**绝不删目标**，暂存文件被清掉，用户数据一字节不动。
///
/// 注入手段：把 `config.json` 换成一个**目录**。`rename(file → dir)` 在 POSIX
/// 与 Windows 上都必败，且必败发生在**替换之前**。旧实现第一步就是
/// `remove_file(&path)`（删目标）——它删不掉这个目录，于是报 `remove ...`
/// 错误；新实现直接报 rename 错误，且目标一个字节没动。断言「错误不是
/// `remove` 开头 + 注入物还在 + 暂存无残留」三条一起，就是这条 bug 的 teeth。
///
/// 跨平台注意：POSIX 上 `rename` 能覆盖已存在文件，所以**不能**用「目标已存在」
/// 当失败注入 —— 那个前提在 Linux 上不成立。
#[test]
fn failed_rename_leaves_the_original_config_intact() {
    let home = tmp_home("f10-rename-fail");
    let dir = home.join(".trace32-agent");
    std::fs::create_dir_all(&dir).unwrap();
    // 注入物：目录顶住 config.json，rename 必败。
    std::fs::create_dir(dir.join("config.json")).unwrap();

    let mut cfg = Map::new();
    cfg.insert("model".into(), json!("p/m"));
    let e = write_config_json(&home, &cfg).expect_err("rename 到目录必须失败");

    // 不许走「删目标」兜底：错误串不是 `remove {path}: ...`。
    assert!(
        !e.to_string().starts_with("remove "),
        "rename 失败不该走删目标路径：{e}"
    );
    // 注入物仍在：没有任何一步删过 config.json。
    assert!(
        dir.join("config.json").is_dir(),
        "rename 失败后目标被删了（删前替换是 F10 的数据丢失路径）"
    );
    // 暂存文件不留垃圾。
    assert!(
        strays(&home).is_empty(),
        "失败后残留暂存文件：{:?}",
        strays(&home)
    );

    // 用户视角：注入物换回原文后，内容逐字节还是原来那份。
    let original = r#"{"model":"keep/me","provider":{"p":{"options":{"apiKey":"sk-1"}}}}"#;
    std::fs::remove_dir(dir.join("config.json")).unwrap();
    std::fs::write(dir.join("config.json"), original).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("config.json")).unwrap(),
        original
    );
    let cfg = load_config_json(&home);
    assert_eq!(cfg["model"], json!("keep/me"), "原配置在失败写之后丢了");
    assert_eq!(cfg["provider"]["p"]["options"]["apiKey"], json!("sk-1"));
}

/// F10(b')：整条 load-modify-write 在写盘失败时**不动用户数据**。
///
/// `save_provider_api_key` 是最常用的写路径（`PUT /auth/{pid}`）。同样的注入
/// 下它必须回 Err，且 `.trace32-agent/` 里除注入物外什么都不留。
#[test]
fn failed_write_does_not_touch_user_config() {
    let home = tmp_home("f10-save-fail");
    let dir = home.join(".trace32-agent");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir(dir.join("config.json")).unwrap();

    let e = save_provider_api_key(&home, "p", "sk-1", None)
        .expect_err("写盘失败必须冒泡成 Err，不能静默");
    assert!(!e.to_string().starts_with("remove "), "{e}");
    assert!(dir.join("config.json").is_dir(), "用户配置被动过了");
}

/// F10(c)：暂存文件名不能是固定的 `config.json.tmp` —— 固定名让所有并发写者
/// 挤在同一个文件上暂存，撕裂的中间态被 rename 发布出去。
///
/// 这条在 `write_config_json` 的**名字选择**上有 teeth：改前恒为
/// `config.json.tmp`，改后带 pid + 序号，同进程连续两次写也不同名。跨进程的
/// 唯一性由 pid 段保证（同进程靠那把互斥锁串行，见 `write.rs` 的模块文档）。
///
/// 断言方式：让父目录**不可写**（只读），于是 `fs::write(tmp)` 必失败 —— 失败
/// 串里带暂存路径，从串里抠出文件名即可。
#[test]
fn staging_file_name_is_not_the_fixed_config_json_tmp() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let home = tmp_home("f10-tmp-name");
        let dir = home.join(".trace32-agent");
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = Map::new();
        cfg.insert("model".into(), json!("p/m"));

        let mut names: Vec<String> = Vec::new();
        for _ in 0..3 {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
            let e = write_config_json(&home, &cfg).unwrap_err().to_string();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            // `write <tmp>: <io>` —— 抠出 `<tmp>` 的 basename。
            let rest = e
                .strip_prefix("write ")
                .unwrap_or_else(|| panic!("错误串形状不对：{e}"));
            let tmp = rest
                .rsplit_once(": ")
                .map(|(n, _)| n.to_string())
                .unwrap_or_default();
            names.push(
                std::path::Path::new(&tmp)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            );
        }
        for n in &names {
            assert!(n.contains(".tmp"), "暂存文件名应含 .tmp 段：{n}");
            assert_ne!(
                n, "config.json.tmp",
                "暂存名仍是固定的 config.json.tmp（并发写者会互相踩）"
            );
        }
        let unique: std::collections::BTreeSet<&String> = names.iter().collect();
        assert_eq!(
            unique.len(),
            names.len(),
            "连续两次写的暂存名相同：{names:?}"
        );
    }
}
