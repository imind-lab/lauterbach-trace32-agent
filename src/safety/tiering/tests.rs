//! `tiering` 的测试（Backend Modularization Task 4：从 `tiering.rs` 的 `mod tests`
//! 搬出，断言逐字不变）。
//!
//! 断言对象分两块，都落在 `tiering` 这一个模块的面上：
//! - `apply_profile` 的分档表（readonly / control / full 各留什么、哪些要门禁）；
//! - `write_gate` 的受保护区写入宽度判定（F1 的 dtype 宽度、F4 的裸十进制地址，
//!   以及两者的交互）。
//!
//! `write_size_bytes` 拆到 `write_gate` 后是 `pub(crate)`（`mod.rs` 不再直接用
//! 它），所以这里显式引它；其余仍走 `use super::*`，与改前一致。

use super::write_gate::write_size_bytes;
use super::*;
use crate::safety::regions::RegionConfigEntry;
use serde_json::json;

fn tools() -> Vec<String> {
    [
        "read_memory",
        "get_state",
        "set_breakpoint",
        "break_",
        "go",
        "step",
        "write_register",
        "write_memory_typed",
        "run_command",
        "unknown_x",
        "load_per_file",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

#[test]
fn readonly_keeps_reads_only() {
    let r = apply_profile(
        &tools(),
        &SafetyProfile::Readonly,
        &ProtectedRegions::defaults(),
    );
    assert!(r.kept.contains(&"read_memory".into()));
    assert!(r.kept.contains(&"get_state".into()));
    assert!(!r.kept.contains(&"set_breakpoint".into()));
    assert!(!r.kept.contains(&"break_".into()));
    assert!(!r.kept.contains(&"write_register".into()));
    assert!(!r.kept.contains(&"unknown_x".into()));
}

#[test]
fn control_keeps_exec_breakpoint_gates_highrisk() {
    let r = apply_profile(
        &tools(),
        &SafetyProfile::Control,
        &ProtectedRegions::defaults(),
    );
    assert!(r.kept.contains(&"set_breakpoint".into()));
    assert!(r.kept.contains(&"break_".into()));
    assert!(r.kept.contains(&"step".into()));
    assert!(!r.kept.contains(&"write_register".into())); // write excluded in control
    assert_eq!(r.interrupt.get("go").unwrap().when, GateWhen::Always);
    assert!(!r.interrupt.contains_key("step")); // low-risk step not gated
}

#[test]
fn full_keeps_writes_with_address_gate() {
    let r = apply_profile(
        &tools(),
        &SafetyProfile::Full,
        &ProtectedRegions::defaults(),
    );
    assert!(r.kept.contains(&"write_register".into()));
    assert!(r.kept.contains(&"unknown_x".into())); // unknown kept+gate in full
    assert!(r.interrupt.contains_key("unknown_x"));
    assert_eq!(
        r.interrupt.get("write_memory_typed").unwrap().when,
        GateWhen::AddressBearing
    );
    assert_eq!(
        r.interrupt.get("write_register").unwrap().when,
        GateWhen::Always
    );
}

/// `apply_profile` 对 `Category::Unknown` 在 `full` 下的**表内**语义：
/// keep + gate（不静默丢弃）。
///
/// 注意这条**不**是对外行为：对外唯一事实来源是 `TierPolicy`，它先按分类表
/// 硬拒 Unknown（`policy.rs::tests::unknown_tool_is_denied_not_gated_in_every_profile`）。
/// 两条测试各钉一层，不再像改前那样对同一件事给相反答案。
#[test]
fn full_keeps_unknown_x_gated_in_full() {
    let r = apply_profile(
        &["unknown_x".to_string()],
        &SafetyProfile::Full,
        &ProtectedRegions::defaults(),
    );
    assert_eq!(r.kept, vec!["unknown_x".to_string()]);
    assert_eq!(r.interrupt.get("unknown_x").unwrap().when, GateWhen::Always);
    // readonly / control 下排除。
    for p in [SafetyProfile::Readonly, SafetyProfile::Control] {
        let r = apply_profile(
            &["unknown_x".to_string()],
            &p,
            &ProtectedRegions::defaults(),
        );
        assert!(r.excluded.contains(&"unknown_x".to_string()), "{p}");
        assert!(!r.kept.contains(&"unknown_x".to_string()), "{p}");
    }
}

#[test]
fn sensitive_write_address_gate() {
    let reg = ProtectedRegions::defaults();
    assert!(is_sensitive_write(
        &json!({"address":"D:0x08000000","type":"32"}),
        &reg
    )); // flash
    assert!(!is_sensitive_write(
        &json!({"address":"D:0x20000000","type":"32"}),
        &reg
    )); // sram
    assert!(is_sensitive_write(
        &json!({"address":"D:0x2001FFFE","type":"64"}),
        &reg
    )); // tail write crosses out of sram
    assert!(is_sensitive_write(&json!({"symbol":"foo"}), &reg)); // no address -> intercept
}

/// broker `Dtype` 枚举的**每一个** dtype 都映到正确字节宽（tool-spec.md
/// §write_memory_typed + broker `src/util/typed.rs::Dtype::width`）。
///
/// 改前 `write_size_bytes` 拿 dtype 串去 `parse::<u64>()`，十个真实 dtype
/// 全部解析失败、一律落到 4 字节默认值 —— `uint64`/`double`/`int64` 实际写
/// 8 字节却只查 4 字节。
#[test]
fn every_broker_dtype_maps_to_its_width() {
    for (dtype, width) in [
        ("int8", 1u64),
        ("uint8", 1),
        ("int16", 2),
        ("uint16", 2),
        ("int32", 4),
        ("uint32", 4),
        ("float", 4),
        ("int64", 8),
        ("uint64", 8),
        ("double", 8),
    ] {
        let args = json!({"address":"D:0x20000000","type":dtype,"value":0});
        assert_eq!(
            write_size_bytes(&args),
            width,
            "dtype {dtype} 宽度错：broker 写 {width} 字节"
        );
    }
}

/// **F1 的逃逸用例**：4 字节窗全 `Rw`、8 字节窗跨进保护区的写入，
/// 必须**不**放行。
///
/// 用一张自定义区表把「Rw 窗」与「保护区」的边界摆出来：`0x2000_0000..0x2000_0007`
/// 是 rw，`0x2000_0008` 起是 flash。8 字节写从 `0x2000_0004` 起会写到
/// `0x2000_000B`，压过 flash 边界。
#[test]
fn wide_dtype_crossing_into_protected_is_not_allowed() {
    let regions = ProtectedRegions::from_config(&[
        RegionConfigEntry {
            start: json!("0x20000000"),
            end: json!("0x20000007"),
            name: Some("tiny-sram".into()),
            access: Some("rw".into()),
        },
        RegionConfigEntry {
            start: json!("0x20000008"),
            end: json!("0x200000FF"),
            name: Some("flash-after".into()),
            access: Some("flash".into()),
        },
    ])
    .unwrap();

    // 4 字节窗（0x20000004..0x20000007）全在 rw 里 → 放行。
    assert!(
        !is_sensitive_write(
            &json!({"address":"D:0x20000004","type":"uint32","value":0}),
            &regions
        ),
        "4 字节窗全 rw，应放行"
    );
    // 同样地址、同样 value，但 dtype 是 uint64（broker 写 8 字节）→
    // 必须拦。改前这里读成 4 字节，返回 false，写就无审批落地了。
    assert!(
        is_sensitive_write(
            &json!({"address":"D:0x20000004","type":"uint64","value":0}),
            &regions
        ),
        "8 字节窗压过 flash 边界，必须拦（F1）"
    );
    // `double` 同理（8 字节）。
    assert!(is_sensitive_write(
        &json!({"address":"D:0x20000004","type":"double","value":0.0}),
        &regions
    ));
    // `int64` 同理。
    assert!(is_sensitive_write(
        &json!({"address":"D:0x20000004","type":"int64","value":0}),
        &regions
    ));
}

/// 认不出的 dtype / 没有 dtype：**fail closed**，按 broker 最宽的可能
/// （8 字节）算，不按 4 字节默认值。
#[test]
fn unknown_or_absent_dtype_fails_closed_to_widest() {
    // 认不出的 dtype 串：按 8 字节算（broker 会拒这个 dtype，但策略侧
    // 不能因为「猜不到」就放行）。
    assert_eq!(write_size_bytes(&json!({"type":"bignum"})), 8);
    assert_eq!(write_size_bytes(&json!({"type":""})), 8);
    // 数值型 `type`（改前的位宽路径）仍然工作 —— 有测试与 e2e 依赖它。
    assert_eq!(write_size_bytes(&json!({"type":8})), 1);
    assert_eq!(write_size_bytes(&json!({"type":16})), 2);
    assert_eq!(write_size_bytes(&json!({"type":64})), 8);
    assert_eq!(write_size_bytes(&json!({"type":32})), 4);
    // 数值型位宽不在表里 → 同样按最宽算。
    assert_eq!(write_size_bytes(&json!({"type":128})), 8);
    // 既无 `type` 也无 `data`（`write_variable` 的形状）→ 最宽。
    assert_eq!(write_size_bytes(&json!({"variable":"x"})), 8);
    // `data` 十六进制串仍按实际长度算（`write_memory` 的形状）。
    assert_eq!(write_size_bytes(&json!({"data":"DEADBEEF"})), 4);
}

/// F1 + F4 的**交互**：两者都喂同一个保护区写门，一个写入可以从两条
/// 独立路径逃过审批。改前 `"2000"` 按 hex 读成 `0x2000`（F4）、`uint64`
/// 按 4 字节算（F1），两条都能放行本该拦下的写。
#[test]
fn wide_dtype_and_bare_decimal_escape_together() {
    // 区表：`0x7D0`（十进制 2000）落 flash；`0x2000`（8192）落 rw。
    let regions = ProtectedRegions::from_config(&[
        RegionConfigEntry {
            start: json!("0x7D0"),
            end: json!("0x7D7"),
            name: Some("protected-low".into()),
            access: Some("flash".into()),
        },
        RegionConfigEntry {
            start: json!("0x2000"),
            end: json!("0x2FFF"),
            name: Some("rw-high".into()),
            access: Some("rw".into()),
        },
    ])
    .unwrap();

    // broker 把裸 `"2000"` 写成十进制 2000 = 0x7D0 → flash，必须拦。
    // 改前 F4 把它读成 0x2000（rw）→ 放行，写就落到 flash 上了。
    assert!(
        is_sensitive_write(&json!({"address":"2000","type":"uint8"}), &regions),
        "裸十进制地址落保护区必须拦（F4）"
    );
    // 两条路径同时作用：裸地址 + 8 字节 dtype，写 0x7D0..0x7D7 全在 flash。
    assert!(is_sensitive_write(
        &json!({"address":"2000","type":"uint64"}),
        &regions
    ));
    // 反向：裸地址落在 rw 区（0x2000 = 十进制 8192 的十六进制写法不是这条；
    // 这里用十进制 8192 表示 rw 区起点），4 字节内放行、8 字节跨界拦。
    let rw_only = ProtectedRegions::from_config(&[RegionConfigEntry {
        start: json!("8192"),
        end: json!("8195"),
        name: Some("tiny-rw".into()),
        access: Some("rw".into()),
    }])
    .unwrap();
    assert!(
        !is_sensitive_write(&json!({"address":"8192","type":"uint32"}), &rw_only),
        "裸十进制 8192 的 4 字节窗全 rw，应放行"
    );
    assert!(
        is_sensitive_write(&json!({"address":"8192","type":"uint64"}), &rw_only),
        "同址 8 字节窗跨出 tiny-rw，必须拦（F1+F4）"
    );
}
